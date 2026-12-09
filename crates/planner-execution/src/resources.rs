//! Private immutable overlays. Shared Core/GUI resources are never overwritten.
use crate::{Result, invalid, png};
use planner_core::config::valid_image_name;
use planner_planning::{
    daily::{Attachment, DailyPlan},
    processing::material_template,
};
use planner_runtime::{
    cache::reject_reparse,
    core::{RunSpec, Task},
    snapshots::safe_path,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};
const MAX_FILES: usize = 50000;
const MAX_BYTES: u64 = 4 * 1024 * 1024 * 1024;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmittedPlan {
    pub plan: DailyPlan,
    pub plan_sha256: String,
    pub attachment_sha256: BTreeMap<String, String>,
}
fn bytes(attachment: &Attachment) -> Result<Vec<u8>> {
    Ok(match attachment {
        Attachment::Json(v) => serde_json::to_vec(v)?,
        Attachment::Png(b) => {
            png::decode(b)?;
            b.clone()
        }
    })
}
pub fn hash(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn core_template_path(path: &Path) -> Result<()> {
    if cfg!(windows) && path.to_string_lossy().encode_utf16().count() >= 260 {
        return Err(invalid(
            "MAA Core template path exceeds the Windows image loader limit; use a shorter state directory",
        ));
    }
    Ok(())
}
fn private_template_path(templates: &Path, name: &str) -> Result<PathBuf> {
    if !valid_image_name(name) {
        return Err(invalid("private template name"));
    }
    if !templates.join("custom-maa-planner").exists() {
        private_directory(templates, "custom-maa-planner")?;
    }
    let path = templates.join(name);
    core_template_path(&path)?;
    Ok(path)
}
fn attachment_name(name: &str) -> Result<()> {
    let path = safe_path(name)?;
    if path.components().count() != 1
        || name.encode_utf16().count() > 240
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        || !matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("json" | "png")
        )
    {
        return Err(invalid("attachment must be one safe .json/.png filename"));
    }
    Ok(())
}
/// Check both new admissions and restored manifests before exporting or using their overlays.
fn validate_templates(plan: &DailyPlan) -> Result<()> {
    if plan
        .resource_images
        .keys()
        .any(|name| !valid_image_name(name))
    {
        return Err(invalid("invalid private template name in frozen plan"));
    }
    for shop in plan
        .shop_contexts
        .iter()
        .chain(plan.shops.iter().map(|phase| &phase.plan))
    {
        shop.navigation_assets.validate_image_names()?;
    }
    for phase in &plan.processing {
        for (index, recipe) in phase.recipes.iter().enumerate() {
            let expected = material_template(&recipe.item_id);
            let key = format!("{}@Material{index}", phase.navigation);
            let template = plan
                .resource_tasks
                .get(&key)
                .and_then(|node| node["template"].as_str());
            if !valid_image_name(&expected) || template != Some(expected.as_str()) {
                return Err(invalid(format!(
                    "invalid frozen processing template for {key}"
                )));
            }
        }
    }
    Ok(())
}
impl AdmittedPlan {
    pub fn freeze(plan: DailyPlan) -> Result<Self> {
        validate_templates(&plan)?;
        let mut attachment_sha256 = BTreeMap::new();
        let mut names = BTreeSet::new();
        for (name, content) in &plan.attachments {
            attachment_name(name)?;
            if !names.insert(name.to_ascii_lowercase()) {
                return Err(invalid("case-aliasing attachment names"));
            }
            attachment_sha256.insert(name.clone(), hash(&bytes(content)?));
        }
        let plan_sha256 = hash(&serde_json::to_vec(&plan)?);
        Ok(Self {
            plan,
            plan_sha256,
            attachment_sha256,
        })
    }
    pub fn verify(&self) -> Result<()> {
        if hash(&serde_json::to_vec(&self.plan)?) != self.plan_sha256
            || self.attachment_sha256.len() != self.plan.attachments.len()
        {
            return Err(invalid("admitted plan digest differs"));
        }
        validate_templates(&self.plan)?;
        for (name, content) in &self.plan.attachments {
            attachment_name(name)?;
            let digest = hash(&bytes(content)?);
            if self.attachment_sha256.get(name) != Some(&digest) {
                return Err(invalid("admitted attachment digest differs"));
            }
            if let Some(expected) = name
                .strip_prefix("image-")
                .and_then(|s| s.strip_suffix(".png"))
                && expected != digest
            {
                return Err(invalid("content-addressed PNG filename differs"));
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub struct ResourceLayout {
    pub core_library: PathBuf,
    /// Actual shared resource directory, not a GUI data directory.
    pub base_resource: PathBuf,
    pub navigation_root: PathBuf,
    pub client_type: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparedTask {
    pub business_id: String,
    pub original_type: String,
    pub core: Task,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MaterializedPlan {
    pub core_library: PathBuf,
    pub client_type: String,
    pub root: PathBuf,
    pub resources: Vec<PathBuf>,
    pub files: BTreeMap<String, PathBuf>,
    pub file_sha256: BTreeMap<String, String>,
    pub artifact_sha256: BTreeMap<PathBuf, String>,
    pub tasks: Vec<PreparedTask>,
    pub admitted: AdmittedPlan,
}
#[cfg(windows)]
fn local_absolute(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    path.is_absolute()
        && matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_)))
}
#[cfg(not(windows))]
fn local_absolute(_: &Path) -> bool {
    false
}
#[cfg(windows)]
pub fn private_directory(parent: &Path, name: &str) -> Result<PathBuf> {
    use planner_runtime::win_security::{create_private_directory, current_process_sid};

    planner_runtime::require_windows()?;
    if !local_absolute(parent) || safe_path(name)?.components().count() != 1 {
        return Err(invalid(
            "private directory requires absolute parent and one safe name",
        ));
    }
    reject_reparse(parent)?;
    if !parent.is_dir() {
        return Err(invalid("private directory parent is not a directory"));
    }
    let path = parent.join(name);
    let sid = current_process_sid()?;
    create_private_directory(&path, &format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;{sid})"))?;
    reject_reparse(&path)?;
    Ok(path)
}
#[cfg(not(windows))]
pub fn private_directory(_parent: &Path, _name: &str) -> Result<PathBuf> {
    planner_runtime::require_windows()?;
    Err(invalid("private directories require Windows ACLs"))
}
#[cfg(windows)]
fn inside(path: &Path, root: &Path) -> Result<bool> {
    let p = fs::canonicalize(path)?.to_string_lossy().to_lowercase();
    let r = fs::canonicalize(root)?.to_string_lossy().to_lowercase();
    Ok(p == r || p.starts_with(&(r + "\\")))
}
#[cfg(not(windows))]
fn inside(path: &Path, root: &Path) -> Result<bool> {
    Ok(fs::canonicalize(path)?.starts_with(fs::canonicalize(root)?))
}
fn assert_frozen_filenames(v: &Value) -> Result<()> {
    match v {
        Value::Object(m) => {
            for (k, v) in m {
                if k == "filename" && !v.as_str().is_some_and(|s| s.starts_with("@file:")) {
                    return Err(invalid(
                        "Core input filename must reference an admitted attachment",
                    ));
                }
                assert_frozen_filenames(v)?;
            }
        }
        Value::Array(a) => {
            for v in a {
                assert_frozen_filenames(v)?;
            }
        }
        _ => {}
    }
    Ok(())
}
fn file_hash(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut chunk = [0; 65536];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        digest.update(&chunk[..n]);
    }
    Ok(hex::encode(digest.finalize()))
}
fn artifact_hashes(root: &Path, hashes: &mut BTreeMap<PathBuf, String>) -> Result<()> {
    reject_reparse(root)?;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        reject_reparse(&path)?;
        if path.is_dir() {
            artifact_hashes(&path, hashes)?;
        } else {
            hashes.insert(path.clone(), file_hash(&path)?);
        }
    }
    Ok(())
}
fn write_new(path: &Path, content: &[u8]) -> Result<()> {
    reject_reparse(path.parent().ok_or_else(|| invalid("file has no parent"))?)?;
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
    let mut f = options.open(path)?;
    f.write_all(content)?;
    f.sync_all()?;
    reject_reparse(path)?;
    Ok(())
}
fn verify_shared_tree(root: &Path, count: &mut usize, total: &mut u64) -> Result<()> {
    reject_reparse(root)?;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        *count += 1;
        if *count > MAX_FILES {
            return Err(invalid("shared snapshot file budget"));
        }
        let path = entry.path();
        reject_reparse(&path)?;
        let meta = entry.metadata()?;
        if meta.is_dir() {
            verify_shared_tree(&path, count, total)?;
        } else if meta.is_file() {
            *total = total
                .checked_add(meta.len())
                .ok_or_else(|| invalid("shared snapshot size overflow"))?;
            if *total > MAX_BYTES {
                return Err(invalid("shared snapshot byte budget"));
            }
        } else {
            return Err(invalid("special file in shared snapshot"));
        }
    }
    Ok(())
}
fn copy_tree(source: &Path, destination: &Path, count: &mut usize, total: &mut u64) -> Result<()> {
    reject_reparse(source)?;
    let mut entries = fs::read_dir(source)?.collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        *count += 1;
        if *count > MAX_FILES {
            return Err(invalid("private resource copy file budget"));
        }
        let name = entry
            .file_name()
            .to_str()
            .ok_or_else(|| invalid("resource filename is not Unicode"))?
            .to_string();
        safe_path(&name)?;
        let src = entry.path();
        reject_reparse(&src)?;
        let dst = destination.join(&name);
        let meta = entry.metadata()?;
        if meta.is_dir() {
            fs::create_dir(&dst)?;
            copy_tree(&src, &dst, count, total)?;
        } else if meta.is_file() {
            *total = total
                .checked_add(meta.len())
                .ok_or_else(|| invalid("resource byte overflow"))?;
            if *total > MAX_BYTES {
                return Err(invalid("private resource copy byte budget"));
            }
            let mut source = fs::File::open(src)?;
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            let mut out = options.open(&dst)?;
            std::io::copy(&mut source, &mut out)?;
            out.sync_all()?;
        } else {
            return Err(invalid("special file in shared resource snapshot"));
        }
    }
    Ok(())
}
pub fn rewrite_refs(v: &Value, files: &BTreeMap<String, PathBuf>) -> Result<Value> {
    Ok(match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| Ok((k.clone(), rewrite_refs(v, files)?)))
                .collect::<Result<_>>()?,
        ),
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|v| rewrite_refs(v, files))
                .collect::<Result<_>>()?,
        ),
        Value::String(s) if s.starts_with("@file:") => {
            let name = &s[6..];
            attachment_name(name)?;
            json!(
                files
                    .get(name)
                    .ok_or_else(|| invalid(format!("frozen attachment reference missing: {name}")))?
                    .to_str()
                    .ok_or_else(|| invalid("non-Unicode Core path"))?
            )
        }
        _ => v.clone(),
    })
}
pub fn materialize(
    admitted: &AdmittedPlan,
    parent: &Path,
    name: &str,
    layout: &ResourceLayout,
) -> Result<MaterializedPlan> {
    admitted.verify()?;
    planner_runtime::require_windows()?;
    if !local_absolute(parent) {
        return Err(invalid(
            "private execution output must be on an absolute local Windows volume",
        ));
    }
    reject_reparse(parent)?;
    reject_reparse(&layout.core_library)?;
    if !layout.core_library.is_absolute() || !layout.core_library.is_file() {
        return Err(invalid(
            "pinned Core library must be an absolute regular file",
        ));
    }
    if admitted
        .plan
        .client_type
        .as_ref()
        .is_some_and(|client| client != &layout.client_type)
    {
        return Err(invalid("plan and resource client differ"));
    }
    if inside(
        parent,
        layout
            .core_library
            .parent()
            .ok_or_else(|| invalid("Core library has no parent"))?,
    )? {
        return Err(invalid(
            "private attempt cannot be inside shared Core library root",
        ));
    }

    if !layout.base_resource.is_absolute()
        || !layout.navigation_root.is_absolute()
        || !matches!(
            layout.client_type.as_str(),
            "Official" | "Bilibili" | "YoStarEN" | "YoStarJP" | "YoStarKR" | "txwy"
        )
    {
        return Err(invalid(
            "absolute frozen resources and supported client required",
        ));
    }
    for source in [&layout.base_resource, &layout.navigation_root] {
        reject_reparse(source)?;
        if !source.is_dir() {
            return Err(invalid("resource snapshot directory missing"));
        }
        verify_shared_tree(source, &mut 0, &mut 0)?;
        if inside(parent, source)? {
            return Err(invalid("private attempt cannot be inside shared resources"));
        }
    }
    instance_options(&admitted.plan)?;
    for task in &admitted.plan.tasks {
        assert_frozen_filenames(&serde_json::to_value(&task.params)?)?;
    }
    if layout
        .base_resource
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("resource"))
        && inside(parent, layout.base_resource.parent().unwrap())?
    {
        return Err(invalid(
            "attempt must be outside the shared resource loader root",
        ));
    }
    let root = private_directory(parent, name)?;
    let files_dir = private_directory(&root, "files")?;
    let overlay = private_directory(&root, "task-resources")?;
    let overlay_resource = private_directory(&overlay, "resource")?;
    let templates = private_directory(&overlay_resource, "template")?;
    let mut files = BTreeMap::new();
    for (name, content) in &admitted.plan.attachments {
        let path = files_dir.join(name);
        let content = bytes(content)?;
        write_new(&path, &content)?;
        if hash(&fs::read(&path)?) != admitted.attachment_sha256[name] {
            return Err(invalid("written attachment hash differs"));
        }
        files.insert(name.clone(), path);
    }
    for (name, reference) in &admitted.plan.resource_images {
        let ref_name = reference
            .strip_prefix("@file:")
            .ok_or_else(|| invalid("private template requires frozen attachment"))?;
        let path = files
            .get(ref_name)
            .ok_or_else(|| invalid("private PNG attachment missing"))?;
        let content = fs::read(path)?;
        png::decode(&content)?;
        let template = private_template_path(&templates, name)?;
        write_new(&template, &content)?;
    }
    // Match upstream MaterialSynthesisImageAnalyzer's 1.2 icon scale in an owned template.
    let mut processing_images = BTreeSet::new();
    for phase in &admitted.plan.processing {
        planner_planning::processing::validate_recipe_dependencies(&phase.recipes)?;
        let item_ids = phase.recipes.iter().map(|r| r.item_id.as_str()).chain(
            phase
                .nine_colored_deer
                .iter()
                .flat_map(|d| d.padding_recipes.iter().map(|r| r.item_id.as_str())),
        );
        for item_id in item_ids {
            let name = material_template(item_id);
            if !processing_images.insert(name.clone()) {
                continue;
            }
            let source = layout
                .base_resource
                .join("template/items")
                .join(format!("{item_id}.png"));
            reject_reparse(&source)?;
            let mut content = vec![];
            fs::File::open(&source)?
                .take((png::MAX_BYTES + 1) as u64)
                .read_to_end(&mut content)?;
            let decoded = png::decode(&content)?.to_rgb8();
            let width = (f64::from(decoded.width()) * 1.2).round() as u32;
            let height = (f64::from(decoded.height()) * 1.2).round() as u32;
            let scaled = image::imageops::resize(
                &decoded,
                width,
                height,
                image::imageops::FilterType::Triangle,
            );
            let template = private_template_path(&templates, &name)?;
            write_new(
                &template,
                &png::encode(&image::DynamicImage::ImageRgb8(scaled))?,
            )?;
        }
    }
    let private_nodes = admitted.plan.resource_tasks.clone();
    for (name, node) in &private_nodes {
        if !name.strip_prefix("Planner@").is_some_and(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'-'))
        }) || !node.is_object()
        {
            return Err(invalid(
                "private task cannot override shared task namespace",
            ));
        }
    }
    let nodes = rewrite_refs(&serde_json::to_value(&private_nodes)?, &files)?;
    write_tasks(&overlay_resource, nodes)?;
    let base = if layout
        .base_resource
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("resource"))
    {
        layout
            .base_resource
            .parent()
            .ok_or_else(|| invalid("base resources have no parent"))?
            .to_path_buf()
    } else {
        let base = private_directory(&root, "base")?;
        let dest = private_directory(&base, "resource")?;
        copy_tree(&layout.base_resource, &dest, &mut 0, &mut 0)?;
        base
    };
    let mut resources = vec![base];
    let foreign = !matches!(layout.client_type.as_str(), "Official" | "Bilibili");
    if foreign {
        resources.push(
            layout
                .base_resource
                .join("global")
                .join(&layout.client_type),
        );
    }
    resources.push(layout.navigation_root.clone());
    if foreign {
        resources.push(
            layout
                .navigation_root
                .join("resource/global")
                .join(&layout.client_type),
        );
    }
    resources.push(overlay);
    for resource in &resources {
        reject_reparse(resource)?;
        if !resource.is_dir() {
            return Err(invalid("fixed Core resource load directory missing"));
        }
    }
    let mut businesses = BTreeSet::new();
    let mut tasks = vec![];
    for task in &admitted.plan.tasks {
        if task.business_id.is_empty() || !businesses.insert(task.business_id.clone()) {
            return Err(invalid("task business IDs must be nonempty and unique"));
        }
        let core = Task {
            name: task.task_type.clone(),
            params: rewrite_refs(&serde_json::to_value(&task.params)?, &files)?,
        };
        tasks.push(PreparedTask {
            business_id: task.business_id.clone(),
            original_type: task.task_type.clone(),
            core,
        });
    }
    let mut artifact_sha256 = BTreeMap::new();
    artifact_hashes(&root, &mut artifact_sha256)?;
    write_new(
        &root.join("materialized.json"),
        &serde_json::to_vec(
            &json!({"plan_sha256":admitted.plan_sha256,"attachments":admitted.attachment_sha256,"resources":resources,"tasks":tasks}),
        )?,
    )?;
    Ok(MaterializedPlan {
        core_library: layout.core_library.clone(),
        client_type: layout.client_type.clone(),
        root,
        resources,
        files,
        file_sha256: admitted.attachment_sha256.clone(),
        artifact_sha256,
        tasks,
        admitted: admitted.clone(),
    })
}
fn scalar(v: &Value) -> Result<String> {
    Ok(match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => u8::from(*b).to_string(),
        Value::Number(n) => n.to_string(),
        _ => return Err(invalid("Core options must be scalar strings/numbers/bools")),
    })
}
pub fn instance_options(plan: &DailyPlan) -> Result<BTreeMap<i32, String>> {
    let mut instance_options = BTreeMap::new();
    for (k, v) in &plan.options.instance_options {
        let key = match k.as_str() {
            "touch_mode" => 2,
            "deployment_with_pause" => 3,
            "adb_lite_enabled" => 4,
            "client_type" => 6,
            "kill_adb_on_exit" if v == &Value::Bool(false) => continue,
            _ => {
                return Err(invalid(format!(
                    "unsupported or prohibited instance option {k}"
                )));
            }
        };
        instance_options.insert(key, scalar(v)?);
    }
    Ok(instance_options)
}
impl MaterializedPlan {
    pub fn verify_files(&self) -> Result<()> {
        self.admitted.verify()?;
        reject_reparse(&self.root)?;
        for (path, expected) in &self.artifact_sha256 {
            if !inside(path, &self.root)? {
                return Err(invalid("private artifact escaped attempt root"));
            }
            reject_reparse(path)?;
            if file_hash(path)? != *expected {
                return Err(invalid("private resource artifact was modified"));
            }
        }
        if self.files.len() != self.admitted.plan.attachments.len() {
            return Err(invalid("materialized attachment mapping differs"));
        }
        for (name, path) in &self.files {
            if !inside(path, &self.root)? {
                return Err(invalid("attachment escaped attempt root"));
            }
            let expected = self
                .admitted
                .attachment_sha256
                .get(name)
                .ok_or_else(|| invalid("unadmitted materialized attachment"))?;
            if self.file_sha256.get(name) != Some(expected) {
                return Err(invalid("materialized attachment digest mapping differs"));
            }
            reject_reparse(path)?;
            let mut data = vec![];
            fs::File::open(path)?
                .take(32 * 1024 * 1024 + 1)
                .read_to_end(&mut data)?;
            if hash(&data) != *expected {
                return Err(invalid("materialized file was modified after admission"));
            }
        }
        Ok(())
    }
    pub fn apply_to(&self, base: &RunSpec) -> Result<RunSpec> {
        self.verify_files()?;
        reject_reparse(&base.library)?;
        if let Some(parent) = base.library.parent()
            && inside(&self.root, parent)?
        {
            return Err(invalid("attempt directory overlaps shared Core library"));
        }
        if fs::canonicalize(&base.library)? != fs::canonicalize(&self.core_library)? {
            return Err(invalid(
                "Core library differs from materialized pinned resources",
            ));
        }
        let mut spec = base.clone();
        spec.client_type = self.client_type.clone();
        spec.resources = self.resources.clone();
        spec.work_dir = self.root.clone();
        spec.callbacks = self.root.join("callbacks.jsonl");
        spec.tasks = self.tasks.iter().map(|t| t.core.clone()).collect();
        spec.core = self.admitted.plan.core.clone();
        spec.ocr = self.admitted.plan.options.ocr.clone();
        spec.instance_options = instance_options(&self.admitted.plan)?;
        if let Some(client) = &self.admitted.plan.client_type {
            spec.client_type = client.clone();
        }
        spec.validate()?;
        Ok(spec)
    }
}

/// One immutable dynamic overlay. Its manifest never rewrites the initial admitted manifest.
#[derive(Clone, Debug)]
pub struct PhaseResource {
    pub root: PathBuf,
    pub files: BTreeMap<String, PathBuf>,
    pub hashes: BTreeMap<PathBuf, String>,
}
impl PhaseResource {
    pub fn verify(&self) -> Result<()> {
        reject_reparse(&self.root)?;
        for (path, expected) in &self.hashes {
            reject_reparse(path)?;
            if !inside(path, &self.root)? || file_hash(path)? != *expected {
                return Err(invalid("dynamic phase resource changed"));
            }
        }
        Ok(())
    }
}
pub fn materialize_phase(
    parent: &Path,
    name: &str,
    nodes: &BTreeMap<String, Value>,
    attachments: &BTreeMap<String, Attachment>,
) -> Result<PhaseResource> {
    let root = private_directory(parent, name)?;
    let resource = private_directory(&root, "resource")?;
    let directory = private_directory(&root, "files")?;
    let mut files = BTreeMap::new();
    for (name, value) in attachments {
        attachment_name(name)?;
        let path = if matches!(value, Attachment::Png(_)) {
            // Core resolves templates from resource/template, not absolute file references.
            let templates = resource.join("template");
            if !templates.exists() {
                private_directory(&resource, "template")?;
            }
            private_template_path(&templates, &format!("custom-maa-planner/{name}"))?
        } else {
            directory.join(name)
        };
        write_new(&path, &bytes(value)?)?;
        files.insert(name.clone(), path);
    }
    for (name, value) in nodes {
        if !name.strip_prefix("Planner@").is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'-'))
        }) || !value.is_object()
        {
            return Err(invalid("dynamic node namespace"));
        }
    }
    let document = rewrite_refs(&serde_json::to_value(nodes)?, &files)?;
    write_tasks(&resource, document)?;
    let mut hashes = BTreeMap::new();
    artifact_hashes(&root, &mut hashes)?;
    write_new(
        &root.join("phase-manifest.json"),
        &serde_json::to_vec(&hashes)?,
    )?;
    hashes.insert(
        root.join("phase-manifest.json"),
        file_hash(&root.join("phase-manifest.json"))?,
    );
    let phase = PhaseResource {
        root,
        files,
        hashes,
    };
    phase.verify()?;
    Ok(phase)
}

fn write_tasks(resource: &Path, document: serde_json::Value) -> Result<()> {
    let directory = private_directory(resource, "tasks")?;
    let nodes = serde_json::from_value(document)?;
    for (group, nodes) in planner_planning::private_graph::grouped(nodes) {
        write_new(
            &directory.join(format!("{group}.json")),
            &serde_json::to_vec(&nodes)?,
        )?;
    }
    Ok(())
}

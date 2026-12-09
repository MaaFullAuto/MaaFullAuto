//! Deterministic fixed-container sprite navigation, with no screenshots or prefab guesses.
use crate::{
    Result, invalid,
    prepare::{SnapshotPin, decode},
    sha256,
};
use image::{
    DynamicImage, ImageFormat, RgbImage, RgbaImage,
    imageops::{FilterType, crop_imm, resize},
};
use planner_planning::{
    catalog::GameCatalog,
    shop::{NavigationAssets, NavigationEntry},
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Cursor,
};
pub const REVISION: &str = "masked-sprites-rust-4";
const SCALES: [(u32, u32); 4] = [(1, 1), (3, 4), (2, 3), (1, 2)];
pub fn ui_id(catalog: &GameCatalog, activity: &str) -> Result<String> {
    let basic = &catalog.activity_table["basicInfo"][activity];
    if !basic.is_object() {
        return Err(invalid("activity not present in pinned catalog"));
    }
    let kind = basic["type"].as_str().unwrap_or("");
    let candidate = kind
        .strip_prefix("TYPE_ACT")
        .and_then(|v| {
            let digits = v.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits == 0 {
                return None;
            }
            let suffix = &v[digits..];
            (suffix == "SIDE"
                || suffix == "SRE"
                || suffix
                    .strip_prefix('D')
                    .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit())))
            .then(|| format!("act{}", v.to_lowercase()))
        })
        .unwrap_or_else(|| activity.into());
    if candidate.is_empty()
        || !candidate
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(invalid("activity UI ID"));
    }
    Ok(candidate)
}
fn size(w: u32, h: u32, n: u32, d: u32) -> (u32, u32) {
    // Integer round-to-even, matching the original scale grid without float drift.
    fn round(v: u32, n: u32, d: u32) -> u32 {
        let x = v * n;
        let q = x / d;
        let r = x % d;
        q + u32::from(r * 2 > d || (r * 2 == d && q % 2 == 1))
    }
    (round(w, n, d), round(h, n, d))
}
fn variances(image: &RgbImage) -> [f64; 3] {
    let mut sum = [0.; 3];
    let mut sq = [0.; 3];
    let count = (image.width() * image.height()) as f64;
    for p in image.pixels() {
        for c in 0..3 {
            let v = p[c] as f64;
            sum[c] += v;
            sq[c] += v * v;
        }
    }
    std::array::from_fn(|c| sq[c] / count - (sum[c] / count).powi(2))
}
fn encode(image: RgbImage, images: &mut BTreeMap<String, Vec<u8>>) -> Result<String> {
    let mut bytes = Cursor::new(vec![]);
    DynamicImage::ImageRgb8(image).write_to(&mut bytes, ImageFormat::Png)?;
    let bytes = bytes.into_inner();
    let digest = sha256(&bytes);
    let name = format!(
        "custom-maa-planner/custom-maa-planner-nav-{}.png",
        &digest[..24]
    );
    if images.get(&name).is_some_and(|previous| previous != &bytes) {
        return Err(invalid("navigation image filename collision"));
    }
    images.insert(name.clone(), bytes);
    Ok(name)
}
pub fn build(pin: &SnapshotPin, ui: &str) -> Result<NavigationAssets> {
    if ui.is_empty()
        || !ui
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(invalid("navigation UI ID"));
    }
    let root = format!("dyn/activity/[uc]{ui}/prefabs/");
    let entry_panels = [format!("{ui}_activity_stage"), format!("panel_{ui}_entry")];
    let mut images = BTreeMap::new();
    let mut entries = BTreeMap::new();
    let mut sources = BTreeMap::new();
    let mut load = |path: &str| -> Result<RgbaImage> {
        let bytes = pin.read(path)?;
        sources.insert(path.to_owned(), sha256(&bytes));
        decode(&bytes)
    };
    for (role, file) in [("shop", "shop"), ("missions", "mission")] {
        let mut variants = vec![];
        let sprites = [
            format!("bg_{file}"),
            format!("bg_{file}_02"),
            format!("btn_{file}_text"),
        ];
        for (panel, sprite) in entry_panels
            .iter()
            .flat_map(|panel| sprites.iter().map(move |sprite| (panel, sprite)))
        {
            let path = format!("{root}{panel}/{sprite}.png");
            if !pin.manifest.assets.iter().any(|a| a.id == path) {
                continue;
            }
            let original = load(&path)?;
            // Antialiased strokes in button labels often have no fully opaque center.
            // Background artwork retains the existing opaque-pixel mask.
            let min_alpha = if sprite.starts_with("btn_") { 153 } else { 255 };
            for (n, d) in SCALES {
                let (w, h) = size(original.width(), original.height(), n, d);
                if w < 8 || h < 8 || w > 1280 || h > 720 {
                    continue;
                }
                let image = resize(&original, w, h, FilterType::Lanczos3);
                let mut masked = RgbImage::new(w, h);
                let mut points = vec![];
                for (x, y, p) in image.enumerate_pixels() {
                    let rgb = if p[3] >= min_alpha {
                        [p[0], p[1], p[2]]
                    } else {
                        [0, 0, 0]
                    };
                    masked.put_pixel(x, y, image::Rgb(rgb));
                    if *rgb.iter().max().unwrap() >= 8 {
                        points.push((x, y));
                    }
                }
                if points.len() < 16 || variances(&masked).into_iter().fold(0f64, f64::max) < 1. {
                    continue;
                }
                let (x, y) = points
                    .into_iter()
                    .min_by_key(|(x, y)| {
                        let dx = 2 * (*x as i64) - w as i64;
                        let dy = 2 * (*y as i64) - h as i64;
                        (dx * dx + dy * dy, *x, *y)
                    })
                    .unwrap();
                variants.push(NavigationEntry {
                    template: encode(masked, &mut images)?,
                    rect_move: [x as i32, y as i32, 1, 1],
                    size: [w, h],
                });
            }
        }
        if variants.is_empty() {
            return Err(invalid(format!(
                "missing recognizable {role} fixed-path sprite"
            )));
        }
        entries.insert(role.into(), variants);
    }
    let banner_path = ["img_bkg", "img_title"]
        .map(|name| format!("{root}shop/title_shop_{ui}/{name}.png"))
        .into_iter()
        .find(|path| pin.manifest.assets.iter().any(|asset| &asset.id == path))
        .ok_or_else(|| invalid("missing fixed-path shop banner"))?;
    let banner = load(&banner_path)?;
    let mut candidates = vec![];
    if banner.width() >= 128 && banner.height() >= 64 {
        for y in (0..=banner.height() - 64).step_by(32) {
            for x in (0..=banner.width() - 128).step_by(32) {
                let patch = crop_imm(&banner, x, y, 128, 64).to_image();
                if patch.pixels().any(|p| p[3] != 255) {
                    continue;
                }
                let rgb = DynamicImage::ImageRgba8(patch).to_rgb8();
                let variance = variances(&rgb).iter().sum::<f64>();
                if variance >= 500. {
                    candidates.push((variance, x, y));
                }
            }
        }
    }
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(b.2.cmp(&a.2)));
    let mut selected: Vec<[u32; 4]> = vec![];
    for (_, x, y) in candidates {
        if selected.iter().any(|[ox, oy, _, _]| {
            let w = (x + 128).min(ox + 128).saturating_sub(x.max(*ox));
            let h = (y + 64).min(oy + 64).saturating_sub(y.max(*oy));
            w * h > 128 * 64 / 4
        }) {
            continue;
        }
        selected.push([x, y, 128, 64]);
        if selected.len() == 3 {
            break;
        }
    }
    if selected.is_empty() {
        return Err(invalid("shop banner lacks opaque detail"));
    }
    let mut ready = BTreeSet::new();
    for [x, y, w, h] in &selected {
        let rgb = DynamicImage::ImageRgba8(crop_imm(&banner, *x, *y, *w, *h).to_image()).to_rgb8();
        for (n, d) in SCALES {
            let (w, h) = size(*w, *h, n, d);
            ready.insert(encode(
                resize(&rgb, w, h, FilterType::Lanczos3),
                &mut images,
            )?);
        }
    }
    let result = NavigationAssets {
        entries,
        shop_ready: ready.into_iter().collect(),
        images,
        source: json!({"revision":REVISION,"ui_id":ui,"activity_id":pin.manifest.source["activity_id"],"snapshot":pin.prepared.identity,"res_version":pin.prepared.res_version,"manifest_sha256":sha256(&serde_json::to_vec(&pin.manifest)?),"sprites":sources,"shop_patches":selected}),
    };
    result.validate()?;
    Ok(result)
}

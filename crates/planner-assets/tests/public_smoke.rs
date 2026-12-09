//! Explicitly ignored: bounded public reads, no account, APK installation or emulator.
#![cfg(windows)]
use planner_assets::{
    catalog,
    prepare::{EXPORTER_SHA256, Exporter, NativeExporter, inspect_source},
};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::http::PublicClient;

#[test]
#[ignore = "explicit public network and bundled exporter smoke"]
fn official_metadata_catalog_and_fixed_exporter() {
    let root = std::env::var_os("MAA_PUBLIC_SMOKE_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("maa-public-assets-smoke"));
    std::fs::create_dir_all(&root).unwrap();
    let client = PublicClient::new().unwrap();
    let cancel = Cancellation::new();
    let mut failures = vec![];
    match inspect_source(&client, &cancel) {
        Ok(source) => println!(
            "official metadata: {}",
            serde_json::to_string(&source).unwrap()
        ),
        Err(error) => failures.push(format!("official metadata: {error}")),
    }
    match catalog::load(&client, &root, &cancel) {
        Ok(catalog) => println!(
            "catalog commit={} tables={}",
            catalog.game.commit,
            catalog.hashes.len()
        ),
        Err(error) => failures.push(format!("catalog: {error}")),
    }
    match NativeExporter.prepare_tool(&client, &root.join("activity-assets"), &cancel) {
        Ok(dll) => println!(
            "fixed exporter verified sha256={EXPORTER_SHA256} dll={}",
            dll.display()
        ),
        Err(error) => failures.push(format!("fixed exporter: {error}")),
    }
    println!("public smoke cache={}", root.display());
    for error in &failures {
        eprintln!("{error}");
    }
    assert!(
        failures.is_empty(),
        "public smoke encountered {} source errors",
        failures.len()
    );
}

#[test]
#[ignore = "explicit bounded official activity bundle download and real pinned AssetStudio export"]
fn official_small_bundle_real_export() {
    let root = std::env::var_os("MAA_PUBLIC_SMOKE_ROOT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("maa-public-assets-smoke"));
    let client = PublicClient::new().unwrap();
    let options = planner_assets::Options {
        activity_id: "act55side".into(),
        bundles: vec!["activity/[uc]act55side.ab".into()],
        resolve_dependencies: false,
        max_bundle_bytes: 64 * 1024 * 1024,
        max_output_bytes: 128 * 1024 * 1024,
        export_timeout_secs: 120,
    };
    let pin = planner_assets::prepare(
        &client,
        &NativeExporter,
        &root,
        &options,
        &Cancellation::new(),
    )
    .unwrap();
    println!(
        "real official bundle exported: {}",
        serde_json::to_string(&pin.prepared).unwrap()
    );
    assert!(pin.prepared.asset_count > 0);
    let navigation = planner_assets::navigation::build(&pin, "act55side").unwrap();
    println!(
        "generated navigation: shop={} missions={} ready={} images={}",
        navigation.entries["shop"].len(),
        navigation.entries["missions"].len(),
        navigation.shop_ready.len(),
        navigation.images.len()
    );
}

use planner_core::{
    config::{
        self, GpuAdapter, Ocr, Snapshot,
        workspace::{Business, DEFAULT_CONFIG, Documents},
    },
    state::Store,
};
use serde_json::json;
use std::{fs, path::Path};
// Build independent test documents from the installation template and explicit test values.
fn daemon_with(overrides: &str) -> String {
    fn apply(table: &mut toml::Table, fields: toml::Table) {
        for (key, value) in fields {
            match (table.get_mut(&key), value) {
                (Some(toml::Value::Table(existing)), toml::Value::Table(child)) => {
                    apply(existing, child)
                }
                (_, value) => {
                    table.insert(key, value);
                }
            }
        }
    }
    let mut root: toml::Table = toml::from_str(DEFAULT_CONFIG).unwrap();
    apply(&mut root, toml::from_str(overrides).unwrap());
    toml::to_string(&root).unwrap()
}

fn write_settings(path: &Path, overrides: impl AsRef<str>) -> std::io::Result<()> {
    fs::write(path, daemon_with(overrides.as_ref()))
}

fn install(path: &Path, accounts: &[(&str, &str)]) {
    fs::write(path, DEFAULT_CONFIG).unwrap();
    fs::create_dir(path.parent().unwrap().join("profiles")).unwrap();
    for (name, text) in accounts {
        fs::write(
            path.parent()
                .unwrap()
                .join("profiles")
                .join(format!("{name}.toml")),
            text,
        )
        .unwrap();
    }
}
const PROFILE: &str = "name='alpha'\nenabled=true\n[[schemes]]\nid='daily'\ntasks=['fight','credit','recruit','rewards']\n";
#[test]
fn roster_facilities_inherit_in_order_and_only_apply_to_shift_tasks() {
    let mut docs = Documents {
        daemon: DEFAULT_CONFIG.into(),
        accounts: [("alpha".into(), "name='alpha'\n[infrast]\nfile='base.json'\nfacility_order=['Dorm','Processing','AssistantChange']\n[[schemes]]\nid='one'\ntasks=['infrast']\n[[schemes]]\nid='two'\ntasks=['infrast']\n[schemes.infrast]\nfacility_order=['Training','Trade']".into())].into(),
    };
    let cfg = docs.compile(Path::new("config.toml")).unwrap();
    for (schedule, expected) in cfg.schedules.iter().zip([
        json!(["Dorm", "Processing", "AssistantChange"]),
        json!(["Training", "Trade"]),
    ]) {
        assert_eq!(schedule.tasks[0].params["facility"], expected);
        assert!(schedule.core.get("Infrast", "facility").is_none());
        for key in [
            "continue_training",
            "dorm_notstationed_enabled",
            "dorm_trust_enabled",
        ] {
            assert_eq!(schedule.core.get("Infrast", key), Some(&json!(true)));
        }
        assert_eq!(
            schedule.core.get("Mall", "force_shopping_if_credit_full"),
            Some(&json!(true))
        );
    }
    docs.accounts
        .get_mut("alpha")
        .unwrap()
        .push_str("\n[schemes.core.Infrast]\nfacility=['Power']\n");
    let cfg = docs.compile(Path::new("config.toml")).unwrap();
    assert_eq!(
        cfg.schedules[1].core.get("Infrast", "facility"),
        Some(&json!(["Power"]))
    );
    docs.accounts.get_mut("alpha").unwrap().push_str("\n[[schemes]]\nid='typo'\ntasks=['infrast']\n[schemes.infrast]\nfacility_order=['Procesing']");
    assert!(docs.compile(Path::new("config.toml")).is_err());
}

#[test]
fn core_parameters_inherit_per_task_and_parameter_across_all_three_layers() {
    use serde_json::json;
    let mut documents = Documents {
        daemon: daemon_with("[core.Fight]\nstage='1-7'\nmedicine=3\ndrops={a=1,b=2}\n[core.Mall]\nbuy_first=['A']"),
        accounts: [("alpha".into(), "name='alpha'\n[core.Fight]\nmedicine=0\ndrops={c=3}\n[core.Mall]\nblacklist=['B']\n[[schemes]]\nid='one'\ntasks=['credit']\n[schemes.core.Fight]\nstage=''\ndrops={}\n[schemes.core.Mall]\nbuy_first=[]\nfuture=false\n[[schemes]]\nid='two'\ntasks=['rewards']".into())].into(),
    };
    let config = documents.compile(Path::new("config.toml")).unwrap();
    for (schedule, fight, buy_first) in [
        (
            &config.schedules[0],
            json!({"series":0,"medicine_expire_days":2,"stage":"","medicine":0,"drops":{}}),
            json!([]),
        ),
        (
            &config.schedules[1],
            json!({"series":0,"medicine_expire_days":2,"stage":"1-7","medicine":0,"drops":{"c":3}}),
            json!(["A"]),
        ),
    ] {
        assert_eq!(
            serde_json::to_value(schedule.core.for_task("Fight")).unwrap(),
            fight
        );
        assert_eq!(schedule.core.get("Mall", "buy_first"), Some(&buy_first));
        assert_eq!(schedule.core.get("Mall", "blacklist"), Some(&json!(["B"])));
    }
    assert_eq!(
        config.schedules[0].core.get("Mall", "future"),
        Some(&json!(false))
    );
    assert_eq!(config.schedules[0].tasks.len(), 1);
    documents.daemon = daemon_with("[core]\nFight=3");
    assert!(documents.compile(Path::new("config.toml")).is_err());
}

#[test]
fn profile_defaults_business_order_lifecycle_and_namespaced_schedules() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(
        &path,
        &[
            ("alpha", PROFILE),
            ("beta", &PROFILE.replace("alpha", "beta")),
        ],
    );
    let snapshot = Snapshot::load(&path).unwrap();
    let config = &snapshot.config;
    assert_eq!(config.profiles[0].emulator_name(), "alpha");
    assert_eq!(config.profiles[0].name, "alpha");
    let mut archived = serde_json::to_value(&config.profiles[0]).unwrap();
    archived["auth_name"] = "obsolete".into();
    let stored: planner_core::config::Profile = serde_json::from_value(archived).unwrap();
    assert_eq!(stored.name, "alpha");
    assert!(
        serde_json::to_value(stored)
            .unwrap()
            .get("auth_name")
            .is_none()
    );
    assert_eq!(config.maa_core.directory, root.path().join("runtimes"));
    assert_eq!(config.skland.auth_dir, root.path().join("auth"));
    assert_ne!(config.schedules[0].id, config.schedules[1].id);
    let daily = &config.schedules[0];
    assert_eq!(
        daily
            .tasks
            .iter()
            .map(|t| t.task_type.as_str())
            .collect::<Vec<_>>(),
        ["Fight", "Fight", "Mall", "Recruit", "Award"]
    );
    assert_eq!(daily.tasks[0].params["stage"], "Annihilation");
    assert_eq!(
        daily.core.get("Fight", "medicine_expire_days"),
        Some(&json!(2))
    );
    assert_eq!(daily.core.get("Fight", "series"), Some(&json!(0)));
    assert!(!daily.tasks[0].params.contains_key("times"));
    assert!(!daily.tasks[1].params.contains_key("expiring_medicine"));
    assert_eq!(daily.tasks[2].params["credit_fight"], true);
    assert_eq!(daily.core.for_task("Recruit").unwrap()["times"], 4);
    assert_eq!(
        daily.core.for_task("Recruit").unwrap()["level3_recruitment_permit_reserve"],
        50
    );
    let startup = daily.session.startup.as_ref().unwrap();
    assert_eq!(startup["client_type"], "Official");
    assert_eq!(
        daily.core.for_task("StartUp").unwrap()["start_game_enabled"],
        true
    );
    assert_eq!(
        daily.session.closedown.as_ref().unwrap()["client_type"],
        "Official"
    );
    let restored = Snapshot::parse(&snapshot.content, &path).unwrap();
    assert_eq!(restored.revision, snapshot.revision);
}
#[test]
fn strict_public_schema_rejects_core_tasks_unknown_values_and_file_identity_mismatch() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    for invalid in [
        PROFILE.replace("'fight'", "'Fight'"),
        PROFILE.replace("'fight'", "'Custom'"),
        PROFILE.replace("'fight'", "'fight','fight'"),
        PROFILE.replace("name='alpha'", "name='other'"),
        format!("{PROFILE}\nparams={{medicine=5}}"),
        PROFILE.replace("'fight'", "'infrast'"),
    ] {
        fs::write(root.path().join("profiles/alpha.toml"), invalid).unwrap();
        assert!(Snapshot::load(&path).is_err());
    }
    assert!(serde_json::from_str::<Business>("\"StartUp\"").is_err());
}
#[test]
fn profile_edits_change_workspace_revision_and_stale_writer_cannot_overwrite_them() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    let first = Snapshot::load(&path).unwrap();
    let mut documents = Documents::decode(&first.content).unwrap();
    documents
        .accounts
        .insert("beta".into(), "name='beta'\nenabled=false\n".into());
    fs::write(
        root.path().join("profiles/alpha.toml"),
        PROFILE.replace("id='daily'", "id='morning'"),
    )
    .unwrap();
    assert!(
        config::publish_source(&path, &documents.encode().unwrap(), Some(&first.revision)).is_err()
    );
    let current = Snapshot::load(&path).unwrap();
    assert_ne!(first.revision, current.revision);
    documents = Documents::decode(&current.content).unwrap();
    documents
        .accounts
        .insert("beta".into(), "name='beta'\nenabled=false\n".into());
    let updated =
        config::publish_source(&path, &documents.encode().unwrap(), Some(&current.revision))
            .unwrap();
    assert!(!fs::read_to_string(&path).unwrap().contains("profiles"));
    assert!(root.path().join("profiles/beta.toml").exists());
    let mut documents = Documents::decode(&updated.content).unwrap();
    documents.accounts.remove("beta");
    config::publish_source(&path, &documents.encode().unwrap(), Some(&updated.revision)).unwrap();
    assert!(!root.path().join("profiles/beta.toml").exists());
}
#[test]
fn replacing_workspace_rejects_unreadable_account_count_and_size_before_publication() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    let before = Snapshot::load(&path).unwrap();
    let mut documents = Documents::decode(&before.content).unwrap();
    for index in 0..100 {
        let name = format!("account-{index}");
        documents
            .accounts
            .insert(name.clone(), format!("name='{name}'"));
    }
    assert!(
        config::publish_source(&path, &documents.encode().unwrap(), Some(&before.revision))
            .is_err()
    );
    assert_eq!(Snapshot::load(&path).unwrap().revision, before.revision);

    let mut documents = Documents::decode(&before.content).unwrap();
    documents.daemon.push('#');
    documents
        .daemon
        .push_str(&"x".repeat(2 * 1024 * 1024 - documents.daemon.len()));
    assert!(
        config::publish_source(&path, &documents.encode().unwrap(), Some(&before.revision))
            .is_err()
    );
    assert_eq!(Snapshot::load(&path).unwrap().revision, before.revision);
}
#[test]
fn interrupted_multi_file_publication_is_completed_before_any_snapshot_is_returned() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    let before = Snapshot::load(&path).unwrap();
    let mut documents = Documents::decode(&before.content).unwrap();
    documents.daemon = daemon_with("cleanup=true");
    documents.accounts.remove("alpha");
    documents
        .accounts
        .insert("beta".into(), "name='beta'\n".into());
    fs::write(
        path.with_extension("pending.json"),
        serde_json::to_vec(&documents).unwrap(),
    )
    .unwrap();
    fs::write(root.path().join("profiles/beta.toml"), "name='beta'\n").unwrap();
    let after = Snapshot::load(&path).unwrap();
    assert_eq!(after.content, documents.encode().unwrap());
    assert!(!root.path().join("profiles/alpha.toml").exists());
    assert!(!path.with_extension("pending.json").exists());
}
#[test]
fn old_single_file_configuration_is_rejected_without_automatic_conversion() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let old = "[[profiles]]\nname='alpha'\n";
    fs::write(&path, old).unwrap();
    assert!(Snapshot::parse(old, &path).is_err());
    assert!(Snapshot::load(&path).is_err());
    let replacement = Documents::for_files(&path, old, Some(Default::default())).unwrap();
    assert!(Snapshot::from_documents(&replacement, &path).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), old);
    assert!(!root.path().join("profiles").exists());
}

#[test]
fn split_profile_rename_moves_state() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    let before = Snapshot::load(&path).unwrap();
    let mut documents = Documents::decode(&before.content).unwrap();
    let raw = documents
        .accounts
        .remove("alpha")
        .unwrap()
        .replace("name='alpha'", "name='renamed'");
    documents.accounts.insert("renamed".into(), raw);
    let mut store = Store::open(&root.path().join("state")).unwrap();
    store
        .put_fact(
            "account.login",
            "alpha",
            None,
            serde_json::json!({"profile":"alpha","time":10}),
        )
        .unwrap();
    store
        .edit_profile(
            &path,
            &documents.encode().unwrap(),
            &before.revision,
            "alpha",
            Some("renamed"),
        )
        .unwrap();
    assert!(store.fact("account.login", "alpha").unwrap().is_none());
    assert_eq!(
        store
            .fact("account.login", "renamed")
            .unwrap()
            .unwrap()
            .value["profile"],
        "renamed"
    );
    assert!(!root.path().join("profiles/alpha.toml").exists());
    assert!(root.path().join("profiles/renamed.toml").exists());
}

#[test]
fn business_policy_inherits_while_execution_environment_is_daemon_only() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(
        &path,
        &[(
            "alpha",
            r#"name='alpha'
[inventory]
chips={"近卫芯片"=8,"先锋芯片"=8}
[inventory.materials]
T3=200
[sidestory]
shop_blacklist=[]
[credit]
support_battle=false
[[schemes]]
id='normal'
tasks=['fight','credit']
[[schemes]]
id='override'
tasks=['fight','credit']
[schemes.fight]
medicine=0
[schemes.core.Fight]
medicine_expire_days=0
[schemes.inventory.materials]
T3=0
"#,
        )],
    );
    write_settings(
        &path,
        r#"cleanup=false
execution_timeout=1000
touch_mode='MaaTouch'
ocr={backend='cpu'}
[fight]
annihilation=false
medicine=7
[inventory.materials]
T3=100
[sidestory]
shop_blacklist=['a','b']
"#,
    )
    .unwrap();
    let cfg = Snapshot::load(&path).unwrap().config;
    let a = &cfg.schedules[0];
    let b = &cfg.schedules[1];
    assert_eq!((a.execution_timeout, b.execution_timeout), (1000, 1000));
    assert_eq!(a.options.instance_options["touch_mode"], "maatouch");
    assert_eq!(a.options.ocr, Some(Ocr::Cpu {}));
    assert_eq!(a.tasks[0].params["medicine"], 7);
    assert_eq!(b.tasks[0].params["medicine"], 0);
    assert_eq!(b.core.get("Fight", "medicine_expire_days"), Some(&json!(0)));
    assert_eq!(a.inventory.materials["T3"], config::StockTarget::Count(200));
    assert_eq!(b.inventory.materials["T3"], config::StockTarget::Count(0));
    assert_eq!(
        a.inventory.materials["固源岩"],
        config::StockTarget::Infinity
    );
    assert!(a.sidestory.shop_blacklist.is_empty());
    assert_eq!(a.inventory.chips.0[0].0, "近卫芯片");
}

#[test]
fn inherited_infrast_paths_keep_the_directory_of_the_layer_that_supplied_them() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(
        &path,
        &[(
            "alpha",
            r#"name='alpha'
[infrast.plans]
normal='../infrast/alpha/normal.json'
three_gold='../infrast/alpha/three-gold.json'
orundum='../infrast/alpha/orundum.json'
sell_only='../infrast/alpha/sell-only.json'
[[schemes]]
id='base'
tasks=['infrast']
[[schemes]]
id='custom'
tasks=['infrast']
[schemes.infrast.plans]
normal='../infrast/alpha/normal.json'
three_gold='../infrast/alpha/three-gold.json'
orundum='../infrast/alpha/custom-orundum.json'
sell_only='../infrast/alpha/sell-only.json'
"#,
        )],
    );
    write_settings(
        &path,
        r#"cleanup=false
[infrast.plans]
normal='infrast/shared/normal.json'
three_gold='infrast/shared/three-gold.json'
orundum='infrast/shared/orundum.json'
sell_only='infrast/shared/sell-only.json'
"#,
    )
    .unwrap();
    let config = Snapshot::load(&path).unwrap().config;
    assert_eq!(
        config.schedules[0].tasks[0].files["three_gold"],
        root.path()
            .join("profiles/../infrast/alpha/three-gold.json")
    );
    assert_eq!(
        config.schedules[0].tasks[0].files["normal"],
        root.path().join("profiles/../infrast/alpha/normal.json")
    );
    assert_eq!(
        config.schedules[1].tasks[0].files["orundum"],
        root.path()
            .join("profiles/../infrast/alpha/custom-orundum.json")
    );
}

#[test]
fn chip_targets_and_extra_exclusions_use_names_and_reject_removed_per_item_goals() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    for text in [
        "[inventory]\nchips={'3211'=8}",
        "[inventory.materials]\n'30013'=100",
        "[fight]\nmaterial_stages={'31033'='R8-11'}",
        "[sidestory]\nexcluded=['糖组']",
        "[fight]\nchip_targets={'先锋芯片'=8}",
        "[fight]\nmaterial_targets={'固源岩组'=200}",
        "[sidestory]\nmaterial_target=200",
    ] {
        write_settings(&path, text).unwrap();
        assert!(Snapshot::load(&path).is_err(), "{text}");
    }
    write_settings(&path, "[inventory.materials]\nRMA70-12=0").unwrap();
    assert!(Snapshot::load(&path).is_ok());
}

#[test]
fn execution_environment_cannot_be_overridden_by_profiles_or_schedules() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    write_settings(
        &path,
        r"ocr={backend='gpu',instance_path='PCI\card',description='Example GPU'}",
    )
    .unwrap();
    let config = Snapshot::load(&path).unwrap().config;
    let ocr = Some(Ocr::Gpu(GpuAdapter {
        instance_path: r"PCI\card".into(),
        description: "Example GPU".into(),
    }));
    assert_eq!(config.maa_core.ocr, ocr);
    assert_eq!(config.schedules[0].options.ocr, ocr);
    for field in [
        "ocr={backend='cpu'}",
        "touch_mode='adb'",
        "execution_timeout=30",
    ] {
        for text in [
            format!("name='alpha'\n{field}"),
            format!("{PROFILE}\n{field}"),
        ] {
            fs::write(root.path().join("profiles/alpha.toml"), text).unwrap();
            assert!(Snapshot::load(&path).is_err(), "{field}");
        }
    }
    fs::write(root.path().join("profiles/alpha.toml"), PROFILE).unwrap();
    for text in [
        "ocr={backend='gpu'}",
        "ocr={backend='gpu',device=0}",
        "ocr={backend='gpu',device=0,description='Example GPU'}",
        "ocr={backend='gpu',description='  '}",
        "ocr={backend='auto',description='Example GPU'}",
        "ocr={backend='gpu',device=-1}",
        "ocr={backend='cpu',device=0}",
        "ocr={backend='gpu',device=2147483648}",
        "cpu_ocr=false",
        "gpu_ocr=false",
    ] {
        write_settings(&path, text).unwrap();
        assert!(Snapshot::load(&path).is_err(), "{text}");
    }
}

#[test]
fn empty_target_maps_clear_inherited_entries_and_base_mode_changes_cancel_the_old_mode() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(
        &path,
        &[(
            "alpha",
            "name='alpha'\n[inventory]\nchips={}\n[infrast]\nfile='../base.json'\n[[schemes]]\nid='run'\ntasks=['fight','infrast']",
        )],
    );
    write_settings(&path, "[inventory]\nchips={'先锋芯片'=8}\n[infrast.plans]\nnormal='n.json'\nthree_gold='g.json'\norundum='o.json'\nsell_only='s.json'").unwrap();
    let config = Snapshot::load(&path).unwrap().config;
    let schedule = &config.schedules[0];
    assert!(schedule.inventory.chips.0.is_empty());
    assert!(schedule.tasks[2].files.is_empty());
    assert!(schedule.tasks[2].file.is_some());
    // Explicit maps at a lower layer replace the complete map, not selected keys.
    fs::write(root.path().join("profiles/alpha.toml"), "name='alpha'\n[[schemes]]\nid='a'\ntasks=['infrast']\n[schemes.infrast.plans]\nnormal='one.json'").unwrap();
    assert!(Snapshot::load(&path).is_err());
}

#[test]
fn only_current_business_fields_are_accepted_at_each_layer() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    for old in [
        "[credit]\nshopping=true",
        "[credit]\nbuy_first=[]",
        "[recruit]\ntimes=4",
        "[rewards]\nactivity_freebies=true",
        "[infrast.processing]\noperators=[]",
        "[infrast.processing]\nallowed_materials={}",
        "[infrast.processing]\ntargets={T4=20}",
    ] {
        write_settings(&path, old).unwrap();
        assert!(Snapshot::load(&path).is_err());
        write_settings(&path, "cleanup=false").unwrap();
        fs::write(
            root.path().join("profiles/alpha.toml"),
            format!("name='alpha'\n{old}"),
        )
        .unwrap();
        assert!(Snapshot::load(&path).is_err());
        let schedule = format!("{PROFILE}\n{}", old.replace('[', "[schemes."));
        fs::write(root.path().join("profiles/alpha.toml"), schedule).unwrap();
        assert!(Snapshot::load(&path).is_err());
        fs::write(root.path().join("profiles/alpha.toml"), PROFILE).unwrap();
    }
}

#[test]
fn only_the_current_expiring_medicine_field_is_accepted() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    for field in [
        "expiring_medicine",
        "expiring_medicine_days",
        "annihilation_times",
        "series",
    ] {
        write_settings(&path, format!("[fight]\n{field}=1")).unwrap();
        assert!(Snapshot::load(&path).is_err(), "{field}");
    }
    for days in [0, 2, 5] {
        write_settings(&path, format!("[core.Fight]\nmedicine_expire_days={days}")).unwrap();
        let cfg = Snapshot::load(&path).unwrap().config;
        assert_eq!(
            cfg.schedules[0].core.get("Fight", "medicine_expire_days"),
            Some(&json!(days))
        );
    }
}

#[test]
fn conflicting_base_modes_and_empty_plan_paths_are_rejected_before_dispatch() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    for invalid in [
        "[infrast]\nfile='base.json'\nplans={normal='n.json'}",
        "[infrast]\nfile=''",
        "[infrast.plans]\nnormal=''",
    ] {
        write_settings(&path, invalid).unwrap();
        assert!(Snapshot::load(&path).is_err(), "{invalid}");
    }
}

#[test]
fn configurable_inventory_ranges_and_automatic_free_rewards_compile() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    for text in [
        "[infrast.inventory]\ngold_low=2000\ngold_high=1000",
        "[infrast.inventory]\nrock_exit=0",
        "[infrast.inventory]\nrock_exit=240",
        "[infrast.inventory]\ndevice_enter=70",
        "[recruit]\npermit_threshold=50",
        "[recruit]\nhigh_stock_slots=4",
        "[recruit]\nlow_stock_slots=1",
    ] {
        write_settings(&path, text).unwrap();
        assert!(Snapshot::load(&path).is_err(), "{text}");
    }
    write_settings(
        &path,
        "[infrast.inventory]\nrock_exit=180\nrock_enter=300\nlmd_min=50000",
    )
    .unwrap();
    let cfg = Snapshot::load(&path).unwrap().config;
    let award = cfg.schedules[0].core.for_task("Award").unwrap();
    for flag in ["orundum", "mining", "specialaccess", "signinevent"] {
        assert_eq!(award[flag], true);
    }
}

#[test]
fn daemon_only_replacement_preserves_profiles_and_returns_the_loaded_revision() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    let before = Snapshot::load(&path).unwrap();
    let saved = config::replace(
        &path,
        &daemon_with("cleanup=true"),
        None,
        Some(&before.revision),
    )
    .unwrap();
    let loaded = Snapshot::load(&path).unwrap();
    assert_eq!(saved.content, loaded.content);
    assert_eq!(saved.revision, loaded.revision);
    assert_eq!(loaded.config.profiles[0].name, "alpha");
    assert_eq!(
        fs::read_to_string(root.path().join("profiles/alpha.toml")).unwrap(),
        PROFILE
    );
    assert!(loaded.config.cleanup.enabled);
    assert!(config::replace(&path, DEFAULT_CONFIG, None, Some(&before.revision)).is_err());
    config::replace(&path, DEFAULT_CONFIG, None, Some(&saved.revision)).unwrap();
}

#[test]
fn fallback_stages_are_validated_before_any_fight_is_scheduled() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    for invalid in ["[]", "['unknown']", "['1-7','1-7']"] {
        let policy = format!("[fight]\nfallback_stages={invalid}");
        let root = daemon_with(&policy);
        assert!(config::replace(&path, &root, None, None).is_err());
        for profile in [
            format!("name='alpha'\n{policy}"),
            format!(
                "name='alpha'\n[[schemes]]\nid='daily'\ntasks=['rewards']\n[schemes.fight]\nfallback_stages={invalid}"
            ),
        ] {
            let docs = Documents::for_files(
                &path,
                DEFAULT_CONFIG,
                Some([("alpha".into(), profile)].into()),
            )
            .unwrap();
            assert!(docs.compile(&path).is_err());
        }
    }
}

#[test]
fn root_replacement_validates_timetable_against_retained_accounts() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    let timer = "[[planning.schedules]]\nid='calendar'\nemulator='alpha'\nmembers=[{account='alpha',scheme='daily'}]";
    let mut docs = planner_core::config::workspace::read(&path).unwrap();
    docs.daemon.push_str(timer);
    let stored = config::replace(&path, &docs.daemon, None, None).unwrap();
    assert_eq!(stored.config.queues[0].id, "calendar");
    let envelope = docs.encode().unwrap();
    for profiles in [None, Some(Default::default())] {
        assert!(config::replace(&path, &envelope, profiles, None).is_err());
    }
    assert_eq!(Snapshot::load(&path).unwrap().revision, stored.revision);
    assert_eq!(
        fs::read_to_string(root.path().join("profiles/alpha.toml")).unwrap(),
        PROFILE
    );
}

#[test]
fn default_template_inventory_and_processing_defaults_apply() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    let snapshot = Snapshot::load(&path).unwrap();
    for retired in ["扭转醇", "轻锰矿", "研磨石", "RMA70-12"] {
        assert_eq!(
            snapshot.config.schedules[0].inventory.materials[retired],
            config::StockTarget::Count(0)
        );
    }
    assert_eq!(
        snapshot.config.schedules[0].inventory.materials["固源岩"],
        config::StockTarget::Infinity
    );
    assert_eq!(
        snapshot.config.schedules[0].inventory.materials["装置"],
        config::StockTarget::Infinity
    );
    assert!(
        snapshot.config.schedules[0].tasks[0]
            .material_stages
            .as_ref()
            .is_none_or(|m| m.0.is_empty())
    );
    let infrast_root = tempfile::tempdir().unwrap();
    let infrast_path = infrast_root.path().join("config.toml");
    install(
        &infrast_path,
        &[(
            "alpha",
            "name='alpha'\n[[schemes]]\nid='daily'\ntasks=['infrast']\n[infrast]\nfile='base.json'\n",
        )],
    );
    let infrast_snap = Snapshot::load(&infrast_path).unwrap();
    let strategy = &infrast_snap.config.schedules[0].tasks[0]
        .processing
        .as_ref()
        .unwrap()
        .strategy
        .0;
    assert_eq!(
        strategy,
        &vec![
            ("蚀清:精二".into(), vec!["T4".into()]),
            ("镜匠:精二".into(), vec!["T4".into()]),
            ("年".into(), vec!["T4".into(), "T5".into()]),
        ]
    );
}

#[test]
fn cache_policy_must_be_usable_before_publishing_config() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let valid = "[cache]\napk_days=1\ndownload_days=3650\ncache_days=1\ncore_keep=100";
    let saved = config::replace(&path, &daemon_with(valid), None, None).unwrap();
    for (field, value) in [
        ("apk_days", 0),
        ("download_days", 3651),
        ("cache_days", 0),
        ("core_keep", 0),
        ("core_keep", 101),
    ] {
        let content = format!("[cache]\n{field}={value}");
        assert!(
            config::replace(&path, &daemon_with(&content), None, Some(&saved.revision)).is_err(),
            "{content}"
        );
    }
    assert_eq!(Snapshot::load(&path).unwrap().revision, saved.revision);
}

#[test]
fn replacing_missing_daemon_file_preserves_existing_windows_profile() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let profiles = root.path().join("profiles");
    fs::create_dir(&profiles).unwrap();
    fs::write(profiles.join("alpha.TOML"), PROFILE).unwrap();
    let saved = config::replace(&path, DEFAULT_CONFIG, None, None).unwrap();
    assert_eq!(saved.config.profiles[0].name, "alpha");
    assert_eq!(Snapshot::load(&path).unwrap().revision, saved.revision);
    assert_eq!(
        fs::read_to_string(profiles.join("alpha.toml")).unwrap(),
        PROFILE
    );
}

#[test]
fn enabled_profiles_share_the_same_case_folded_mumu_binding() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(
        &path,
        &[
            ("first", "name='first'\nenabled=true\nemulator='Straße'"),
            ("second", "name='second'\nenabled=true\nemulator='STRASSE'"),
        ],
    );
    assert!(
        Snapshot::load(&path)
            .unwrap()
            .config
            .shared_emulator("strasse")
    );
}

#[test]
fn account_client_only_accepts_official() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(&path, &[("fixture", "name='fixture'\nclient='Bilibili'\n")]);
    assert!(Snapshot::load(&path).is_err());
    fs::write(
        root.path().join("profiles/fixture.toml"),
        "name='fixture'\nclient='Official'\n",
    )
    .unwrap();
    Snapshot::load(&path).unwrap();
}

#[test]
fn shared_devices_are_derived_from_routes_without_credentials_in_config() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let mut docs = Documents {
        daemon: DEFAULT_CONFIG.into(),
        accounts: [
            (
                "a".into(),
                "name='a'\nenabled=true\nemulator='Shared'".into(),
            ),
            (
                "b".into(),
                "name='b'\nenabled=false\nemulator='shared'".into(),
            ),
        ]
        .into(),
    };
    let config = docs.compile(&path).unwrap();
    assert!(config.shared_emulator("SHARED"));
    assert!(!config.shared_emulator("private"));
    docs.accounts
        .get_mut("a")
        .unwrap()
        .push_str("\nshared_login='1234'");
    assert!(docs.compile(&path).is_err());
}

#[test]
fn shared_timetable_compiles_only_attached_schemes_for_each_clock_and_device() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let mut docs = Documents {
        daemon: daemon_with(r#"
            [[planning.queues]]
            id="rotation"
            accounts=["b","a"]
            [[planning.schedules]]
            id="morning"
            emulator="MuMu 1"
            enabled=true
            times=["07:00"]
            queue="rotation"
            members=[{account="a",scheme="daily"},{account="b",scheme="base"},{account="a",scheme="fight"}]
            [[planning.schedules]]
            id="night"
            emulator="MuMu 2"
            enabled=true
            times=["19:00"]
            queue="rotation"
            members=[{account="a",scheme="fight"}]
            [[planning.schedules]]
            id="alone"
            emulator="MuMu 3"
            times=["12:00"]
            enabled=true
            members=[{account="a",scheme="daily"}]
        "#),
        accounts:[
            ("a".into(),"name='a'\nenabled=true\n[[schemes]]\nid='daily'\ntasks=['credit']\n[[schemes]]\nid='fight'\ntasks=['fight']\n[schemes.fight]\nmedicine=3\n".into()),
            ("b".into(),"name='b'\nenabled=true\n[[schemes]]\nid='base'\ntasks=['recruit']\n".into())
        ].into(),
    };
    let config = docs.compile(&path).unwrap();
    let morning = &config.queues[0];
    assert_eq!(
        morning
            .members
            .iter()
            .map(|m| (m.profile.as_str(), m.schedule.as_str()))
            .collect::<Vec<_>>(),
        [("b", "base"), ("a", "daily"), ("a", "fight")]
    );
    assert_eq!(config.queues[1].members.len(), 1);
    assert_eq!(config.queues[1].route.emulator, "MuMu 2");
    assert!(!config.queues[2].enabled);
    let timed = config
        .schedules
        .iter()
        .filter(|s| s.enabled)
        .collect::<Vec<_>>();
    assert_eq!(timed.len(), 1);
    assert_eq!(timed[0].emulator(), Some("MuMu 3"));
    assert_eq!(timed[0].times, ["12:00"]);
    let q = docs.planning().unwrap();
    let view = serde_json::to_value(&q).unwrap();
    docs.set_planning(&q).unwrap();
    assert_eq!(
        serde_json::to_value(docs.planning().unwrap()).unwrap(),
        view
    );
    let mut dangling_queue = q.clone();
    dangling_queue.schedules[0].queue = Some("missing".into());
    let mut dangling_scheme = q;
    dangling_scheme.schedules[0].members[0].scheme = "missing".into();
    for invalid in [dangling_queue, dangling_scheme] {
        docs.set_planning(&invalid).unwrap();
        assert!(docs.compile(&path).is_err());
    }
}

#[test]
fn core_defaults_are_omitted_unless_the_user_wrote_them() {
    use serde_json::json;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let template = config::workspace::DEFAULT_CONFIG;
    let fields = [
        ("Infrast", "reception_message_board", json!(true)),
        ("Mall", "shopping", json!(true)),
        ("Mall", "buy_first", json!([])),
        ("Mall", "blacklist", json!([])),
        ("Mall", "visit_friends", json!(true)),
        ("Recruit", "expedite", json!(false)),
        (
            "Recruit",
            "recruitment_time",
            json!({"3":540,"4":540,"5":540,"6":540}),
        ),
        ("Award", "award", json!(true)),
        ("Copilot", "support_unit_usage", json!(0)),
    ];
    install(&path, &[("alpha", PROFILE)]);
    fs::write(&path, template).unwrap();
    let snapshot = Snapshot::load(&path).unwrap();
    let schedule = &snapshot.config.schedules[0];
    let farm = &schedule.tasks[1].params;
    assert!(!farm.contains_key("medicine") && !farm.contains_key("stone"));
    for (task, field, _) in &fields {
        assert!(schedule.core.get(task, field).is_none(), "{task}.{field}");
        assert!(
            schedule
                .tasks
                .iter()
                .filter(|t| t.task_type == *task)
                .all(|t| !t.params.contains_key(*field))
        );
    }
    assert_eq!(schedule.core.get("Recruit", "select"), Some(&json!([4, 5])));
    assert_eq!(
        schedule.core.get("Recruit", "confirm"),
        Some(&json!([3, 4, 5]))
    );

    // An explicit value is passed even when it equals the native default.
    let mut explicit: toml::Table = toml::from_str(template).unwrap();
    let fight = explicit["fight"].as_table_mut().unwrap();
    fight.insert("medicine".into(), 0.into());
    fight.insert("originium".into(), 0.into());
    let core = explicit["core"].as_table_mut().unwrap();
    for (task, field, value) in &fields {
        core.entry(*task)
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .unwrap()
            .insert((*field).into(), toml::Value::try_from(value).unwrap());
    }
    let written = toml::to_string(&explicit).unwrap();
    fs::write(&path, &written).unwrap();
    let snapshot = Snapshot::parse(&config::read_source(&path).unwrap(), &path).unwrap();
    let schedule = &snapshot.config.schedules[0];
    assert_eq!(schedule.tasks[1].params["medicine"], 0);
    assert_eq!(schedule.tasks[1].params["stone"], 0);
    for (task, field, value) in &fields {
        assert_eq!(
            schedule.core.get(task, field),
            Some(value),
            "{task}.{field}"
        );
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), written);
}

#[test]
fn deleted_native_defaults_stay_absent_and_planner_policy_is_frozen_for_each_scheme() {
    use serde_json::json;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    install(
        &path,
        &[(
            "alpha",
            "name='alpha'\n[[schemes]]\nid='one'\ntasks=['fight','credit','recruit','rewards','infrast']\n[schemes.infrast]\nfile='base.json'\n[[schemes]]\nid='two'\ntasks=['fight','credit']\n[schemes.inventory]\nchips={}\n[schemes.core.Fight]\nseries=1\n[schemes.credit]\nsupport_battle=false",
        )],
    );
    let mut raw: toml::Table = toml::from_str(config::workspace::DEFAULT_CONFIG).unwrap();
    for (task, field) in [
        ("Recruit", "times"),
        ("Mall", "force_shopping_if_credit_full"),
        ("Award", "mail"),
        ("StartUp", "start_game_enabled"),
        ("Copilot", "ignore_requirements"),
    ] {
        raw["core"][task].as_table_mut().unwrap().remove(field);
    }
    raw["inventory"]["chips"] = 7.into();
    raw["core"]["Fight"]["series"] = 3.into();
    let content = toml::to_string(&raw).unwrap();
    fs::write(&path, &content).unwrap();
    let disk = config::read_source(&path).unwrap();
    assert_eq!(Documents::decode(&disk).unwrap().daemon, content);
    let snapshot = Snapshot::load(&path).unwrap();
    let s = &snapshot.config.schedules[0];
    let stored: config::Schedule =
        serde_json::from_value(serde_json::to_value(s).unwrap()).unwrap();
    for s in [s, &stored] {
        for (task, field) in [
            ("Recruit", "times"),
            ("Mall", "force_shopping_if_credit_full"),
            ("Award", "mail"),
            ("Infrast", "reception_message_board"),
            ("Copilot", "ignore_requirements"),
        ] {
            assert!(s.core.get(task, field).is_none());
            assert!(
                s.tasks
                    .iter()
                    .filter(|t| t.task_type == task)
                    .all(|t| !t.params.contains_key(field))
            );
        }
        assert!(
            !s.session
                .startup
                .as_ref()
                .unwrap()
                .contains_key("start_game_enabled")
        );
        assert!(!s.tasks[0].params.contains_key("times"));
        assert_eq!(s.core.get("Fight", "series"), Some(&json!(3)));
        assert!(s.inventory.chips.iter().all(|(_, n)| *n == 7));
        assert_eq!(s.tasks[2].params["credit_fight"], true);
        assert!(s.core.get("Mall", "credit_fight").is_none());
        assert_eq!(
            s.tasks.last().unwrap().params["facility"],
            json!([
                "Trade",
                "Mfg",
                "Control",
                "Power",
                "Office",
                "Reception",
                "Recycle",
                "Processing",
                "Training",
                "Dorm",
                "AssistantChange"
            ])
        );
        assert_eq!(
            planner_core::maa_task::Task::processing_infrast(Path::new("work.json")).params,
            json!({"facility":["Processing"], "filename":"work.json", "mode":10000})
        );
    }
    let second = &snapshot.config.schedules[1];
    assert_eq!(second.core.get("Fight", "series"), Some(&json!(1)));
    assert!(second.inventory.chips.0.is_empty());
    assert_eq!(second.tasks[2].params["credit_fight"], false);
}

#[test]
fn config_read_and_replace_reject_old_shapes_without_rewriting_any_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    install(&path, &[("alpha", PROFILE)]);
    let before = Snapshot::load(&path).unwrap();
    for bad in [
        format!("policy_version = 1\n{DEFAULT_CONFIG}"),
        format!("{DEFAULT_CONFIG}\n[[queues]]\nid='old'\nmembers=[]"),
        "maintenance = false".into(),
    ] {
        assert!(config::replace(&path, &bad, None, Some(&before.revision)).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG);
        fs::write(&path, &bad).unwrap();
        assert!(Snapshot::load(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
        fs::write(&path, DEFAULT_CONFIG).unwrap();
    }
    for invalid in [
        PROFILE.replace("[[schemes]]", "[[schedules]]"),
        format!("{PROFILE}times=['02:40']"),
        format!("{PROFILE}enabled=true"),
    ] {
        let profile = dir.path().join("profiles/alpha.toml");
        fs::write(&profile, &invalid).unwrap();
        assert!(Snapshot::load(&path).is_err());
        assert_eq!(fs::read_to_string(profile).unwrap(), invalid);
    }
}

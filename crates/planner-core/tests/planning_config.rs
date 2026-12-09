use planner_core::config::{
    Config, FightPriority, PlanIndex, StockTarget, Strategy, valid_fallback_stage,
    valid_image_name,
    workspace::{DEFAULT_CONFIG, Documents},
};
use std::path::Path;

fn documents(business: &str, policy: &str) -> Documents {
    Documents {
        daemon: format!(
            "{DEFAULT_CONFIG}\n[[planning.schedules]]\nid='clock'\nemulator='MuMu'\nmembers=[{{account='main',scheme='daily'}}]\ntimes=['12:00']"
        ),
        accounts: [(
            "main".into(),
            format!("name='main'\n{policy}\n[[schemes]]\nid='daily'\ntasks=['{business}']"),
        )]
        .into(),
    }
}

fn compile(documents: &Documents) -> planner_core::Result<Config> {
    documents.compile(Path::new("config.toml"))
}

fn validate_task(raw: &str) -> planner_core::Result<()> {
    let mut config = compile(&documents("rewards", ""))?;
    config.schedules[0].tasks = vec![toml::from_str(raw)?];
    config.validate()
}

#[test]
fn expert_files_and_options_are_typed_and_resolved() {
    let mut docs = documents(
        "infrast",
        "[inventory.materials]\nT4=20\nT5=10\n'聚酸酯块'=0\n'固源岩'=+inf\n'装置'=inf\n[infrast.plans]\nnormal='normal.json'\nthree_gold='three.json'\norundum='orundum.json'\nsell_only='sell.json'\n[infrast.processing]\nstrategy={'号角:精二'=['炽合金块'],'年'=['T4','T5','-炽合金块']}\n[infrast.processing.nine_colored_deer]\npadding_materials=['技巧概要·卷1','技巧概要·卷2','碳','T1','T2']",
    );
    docs.daemon = format!("touch_mode='maaTouch'\n{}", docs.daemon);
    let cfg = compile(&docs).unwrap();
    let schedule = &cfg.schedules[0];
    let task = &schedule.tasks[0];
    assert_eq!(task.strategy, Strategy::Expert);
    assert!(matches!(task.plan_index, Some(PlanIndex::Auto(_))));
    assert!(task.files["normal"].is_absolute());
    assert_eq!(
        schedule.inventory.materials["固源岩"],
        StockTarget::Infinity
    );
    assert_eq!(schedule.inventory.materials["装置"], StockTarget::Infinity);
    assert_eq!(
        schedule.inventory.materials["聚酸酯块"],
        StockTarget::Count(0)
    );
    let processing = task.processing.as_ref().unwrap();
    assert_eq!(
        processing.strategy.0,
        vec![
            ("号角:精二".into(), vec!["炽合金块".into()]),
            (
                "年".into(),
                vec!["T4".into(), "T5".into(), "-炽合金块".into()]
            ),
        ]
    );
    let deer = processing.nine_colored_deer.as_ref().unwrap();
    assert_eq!(
        deer.padding_materials,
        vec!["技巧概要·卷1", "技巧概要·卷2", "碳", "T1", "T2"]
    );
    assert_eq!(schedule.options.instance_options["touch_mode"], "maatouch");

    // Reject nine-colored deer (with or without elite suffix), unknown suffixes, and duplicate base names.
    for bad_strategy in [
        "{'干员甲'=['T4'],'九色鹿'=['T4']}",
        "{'九色鹿:精二'=['T4']}",
        "{'号角:精三'=['炽合金块']}",
        "{'号角'=['炽合金块'],'号角:精二'=['炽合金块']}",
    ] {
        let rejected = documents(
            "infrast",
            &format!(
                "[infrast]\nfile='normal.json'\n[infrast.processing]\nstrategy={bad_strategy}"
            ),
        );
        assert!(compile(&rejected).is_err(), "{bad_strategy}");
    }
}

#[test]
fn windows_account_stems_and_case_insensitive_shared_devices() {
    for name in [
        "a:b", "CON", "con.txt", "LPT1", "COM¹", "foo.", "foo ", "bad?", "..",
    ] {
        let docs = Documents {
            daemon: DEFAULT_CONFIG.into(),
            accounts: [(name.into(), format!("name='{name}'"))].into(),
        };
        assert!(compile(&docs).is_err(), "{name}");
    }
    let mut docs = documents("rewards", "enabled=true\nemulator='MuMu'");
    docs.accounts.insert(
        "other".into(),
        "name='other'\nenabled=true\nemulator='mumu'".into(),
    );
    assert!(compile(&docs).unwrap().shared_emulator("MuMu"));
    assert!(compile(&documents("rewards", "auth='other'")).is_err());
}

#[test]
fn reject_invalid_expert_policies() {
    for task in [
        "type='Award'\nstrategy='expert'",
        "type='Infrast'\nstrategy='expert'\nfiles={normal='one.json'}",
        "type='Fight'\npriority=['chips']",
        "type='Fight'\nstrategy='expert'\npriority=[]\nmaterial_stages={}\nfallback_stages=['CE-7']",
        "type='Fight'\nstrategy='expert'\npriority=['chips','chips']\nmaterial_stages={}\nfallback_stages=['1-7']",
        "type='Fight'\nstrategy='expert'\npriority=[]\nmaterial_stages={'晶体元件'='CE-7'}\nfallback_stages=['1-7']",
        "type='Fight'\nprocessing={strategy={A=['T4']}}",
        "type='Infrast'\nplan_index='guess'",
        "type='Infrast'\nfile='x.json'\nparams={filename='evil.json'}",
    ] {
        assert!(validate_task(task).is_err(), "{task}");
    }
    assert!(valid_fallback_stage("R8-11"));
    assert!(valid_fallback_stage("12-17"));
    assert!(valid_fallback_stage("JT8-2"));
    assert!(valid_fallback_stage("M8-8"));
    assert!(valid_fallback_stage("S3-2"));
    assert!(!valid_fallback_stage("CE-7"));
}

#[test]
fn ordered_fallback_and_threshold_policies() {
    let policy = "[inventory]\npurchase_certificates=1500\nlmd=500000\nskill_summaries=[30,40,120]\ncarbons=[20,30,40]\nchips={'先锋芯片'=20,'先锋芯片组'=0}\n[inventory.materials]\nT3=200\n[sidestory]\nshop_blacklist=['家具零件']\n[fight]\nannihilation=false\npriority=['purchase_certificates','materials','lmd','skill_summaries']\nmaterial_stages={'晶体元件'='R8-11','化合切削液'='12-17'}\nfallback_stages=['CE-6','1-7']";
    let cfg = compile(&documents("fight", policy)).unwrap();
    let s = &cfg.schedules[0];
    assert_eq!(
        s.tasks[0].fallback_stages.as_deref().unwrap(),
        ["CE-6", "1-7"]
    );
    assert_eq!(
        s.tasks[0].priority.as_deref().unwrap(),
        [
            FightPriority::PurchaseCertificates,
            FightPriority::Materials,
            FightPriority::Lmd,
            FightPriority::SkillSummaries,
        ]
    );
    assert_eq!(
        s.tasks[0].material_stages.as_ref().unwrap().0,
        vec![
            ("晶体元件".into(), "R8-11".into()),
            ("化合切削液".into(), "12-17".into()),
        ]
    );
    assert_eq!(s.inventory.materials["T3"], StockTarget::Count(200));
    assert_eq!(s.inventory.purchase_certificates, 1500);
    assert_eq!(s.inventory.lmd, 500000);
    assert_eq!(s.inventory.skill_summaries, [30, 40, 120]);
    assert_eq!(s.inventory.carbons, [20, 30, 40]);
    assert_eq!(s.sidestory.shop_blacklist, ["家具零件"]);
    assert!(
        compile(&documents(
            "fight",
            &policy.replace("'CE-6','1-7'", "'CE-6','CE-6'")
        ))
        .is_err()
    );
}

#[test]
fn incomplete_expert_snapshots_and_unbound_clocks_are_rejected() {
    let cfg = compile(&documents("fight", "[fight]\nannihilation=false")).unwrap();
    let complete = serde_json::to_value(&cfg).unwrap();
    for key in ["priority", "material_stages", "fallback_stages"] {
        let mut raw = complete.clone();
        raw["schedules"][0]["tasks"][0]
            .as_object_mut()
            .unwrap()
            .remove(key);
        let incomplete: Config = serde_json::from_value(raw).unwrap();
        assert!(incomplete.validate().is_err(), "{key}");
    }
    let mut missing_route = complete.clone();
    missing_route["queues"][0]
        .as_object_mut()
        .unwrap()
        .remove("route");
    assert!(serde_json::from_value::<Config>(missing_route).is_err());
    let mut unbound = cfg;
    unbound.schedules[0].times.push("12:00".into());
    assert!(unbound.validate().is_err());
}

#[test]
fn annihilation_consumables_are_rejected_before_preparation() {
    for stage in ["Annihilation", "LungmenDowntown@Annihilation"] {
        for strategy in ["fixed", "expert"] {
            let allowed = format!(
                "type='Fight'\nstrategy='{strategy}'\nparams={{stage='{stage}',times=5,medicine=0,stone=0}}"
            );
            assert!(validate_task(&allowed).is_ok());
            for key in [
                "medicine",
                "stone",
                "expiring_medicine",
                "medicine_expire_days",
            ] {
                for value in ["1", "999", "-1", "true", "'0'"] {
                    let invalid = allowed.replace("medicine=0,stone=0", &format!("{key}={value}"));
                    assert!(
                        validate_task(&invalid).is_err(),
                        "accepted {stage} {key}={value}"
                    );
                }
            }
        }
    }
    assert!(validate_task("type='Fight'\nstrategy='expert'\npriority=[]\nmaterial_stages={}\nfallback_stages=['1-7']\nparams={expiring_medicine=999,medicine=0,stone=0}").is_ok());
}

#[test]
fn private_image_name_validation_rejects_traversal_and_unscoped_names() {
    assert!(valid_image_name(
        "custom-maa-planner/custom-maa-planner-flag.png"
    ));
    for name in [
        "Planner@Flag.png",
        "custom-maa-planner/Planner@Flag.png",
        "custom-maa-planner/custom-maa-planner-.png",
        "custom-maa-planner/.png",
        "custom-maa-planner/../flag.png",
        "Flag.png",
    ] {
        assert!(!valid_image_name(name), "{name}");
    }
}

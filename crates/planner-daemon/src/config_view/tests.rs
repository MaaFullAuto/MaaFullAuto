use super::*;
use serde::Deserialize;

#[test]
fn web_policy_fields_match_workspace_configuration() {
    use config::workspace::{Documents, Policy};

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Paths {
        Single(String),
        Group(Vec<String>),
    }

    type Field = (Paths, String, String);

    #[derive(Deserialize)]
    struct PolicySections {
        sections: Vec<(String, Vec<Field>)>,
    }

    let source = include_str!("../../web/schema.js");
    let (_, declaration) = source.split_once("const policySections = ").unwrap();
    let (declaration, _) = declaration
        .split_once("\n  ];")
        .or_else(|| declaration.split_once("\n];"))
        .unwrap();
    let sections: PolicySections = toml::from_str(&format!("sections = {declaration}\n]")).unwrap();
    let defaults = web_policy_defaults();
    let core_tasks = [
        "StartUp",
        "CloseDown",
        "Fight",
        "Recruit",
        "Infrast",
        "Mall",
        "Award",
        "Roguelike",
        "Copilot",
        "SSSCopilot",
        "StrongholdProtocol",
        "ParadoxCopilot",
        "OperBox",
        "Reclamation",
        "Custom",
        "SingleStep",
        "VideoRecognition",
        "SwitchTheme",
    ];
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.toml");
    let mut seen = BTreeSet::new();

    for (_, fields) in sections.sections {
        for (paths, _, field_type) in fields {
            let paths = match paths {
                Paths::Single(path) => vec![path],
                Paths::Group(paths) => paths,
            };
            assert!(!paths.is_empty());
            for path in paths {
                assert!(seen.insert(path.clone()), "duplicate policy field {path}");
                let keys: Vec<_> = path.split('.').collect();
                assert!(
                    keys.len() >= 2 && keys.iter().all(|key| !key.is_empty()),
                    "invalid path {path}",
                );
                if keys[0] == "core" {
                    assert!(
                        keys.len() == 3 && core_tasks.contains(&keys[1]),
                        "unknown Core task or invalid Core path {path}",
                    );
                    continue;
                }
                let value = keys
                    .iter()
                    .try_fold(defaults, |value, key| value.get(*key))
                    .cloned()
                    .unwrap_or_else(|| match path.as_str() {
                        "infrast.plans" => json!({"gold":"plan.json"}),
                        "infrast.processing.strategy" => json!({}),
                        "infrast.processing.nine_colored_deer.padding_materials" => {
                            json!(["技巧概要·卷1", "技巧概要·卷2", "碳"])
                        }
                        _ => match field_type.as_str() {
                            "text" => json!("plan.json"),
                            "bool" => json!(true),
                            "number" | "chips" => json!(1),
                            "index" => json!("auto"),
                            "list" => json!(["年"]),
                            "map" => json!({}),
                            _ => panic!("unsupported field type for {path}: {field_type}"),
                        },
                    });
                let policy = keys
                    .iter()
                    .rev()
                    .fold(value, |value, key| json!({ (*key): value }));
                let policy: Policy = serde_json::from_value(policy)
                    .unwrap_or_else(|error| panic!("{path}: {error}"));
                let account = format!("name='fixture'\n{}", toml::to_string(&policy).unwrap());
                Documents {
                    daemon: config::workspace::DEFAULT_CONFIG.into(),
                    accounts: [("fixture".into(), account)].into(),
                }
                .compile(&config_path)
                .unwrap_or_else(|error| panic!("{path}: {error}"));
            }
        }
    }
    assert!(!seen.is_empty());
}

#[test]
fn orphan_cleanup_preserves_the_exact_revision_of_untouched_documents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let docs = config::workspace::Documents {
        daemon: config::workspace::DEFAULT_CONFIG.into(),
        accounts: [(
            "a".into(),
            "# 账号策略\nname='a'\n[core.Recruit]\nrefresh=false".into(),
        )]
        .into(),
    };
    let previous = Snapshot::parse(&docs.encode().unwrap(), &path).unwrap();
    let edit = full_configuration_save(
        &previous,
        &path,
        "profile.delete",
        &json!({"name":"removed","orphanOnly":true}),
    )
    .unwrap();
    assert_eq!(edit.snapshot.content, previous.content);
    assert_eq!(edit.snapshot.revision, previous.revision);
}

#[test]
fn first_run_writes_the_factory_policy_once_with_custom_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let auth = dir.path().join("custom auth");
    initialize_config(&path, Some(&auth)).unwrap();
    let generated = std::fs::read_to_string(&path).unwrap();
    assert!(generated.ends_with(config::workspace::DEFAULT_CONFIG));
    assert_eq!(Snapshot::load(&path).unwrap().config.skland.auth_dir, auth);
    let mut document: toml::Table = toml::from_str(&generated).unwrap();
    let infrast = document["core"]["Infrast"].as_table_mut().unwrap();
    assert_eq!(infrast["replenish"].as_bool(), Some(true));
    assert!(!infrast.contains_key("reception_message_board"));
    infrast.insert("reception_message_board".into(), false.into());
    let edited = toml::to_string(&document).unwrap();
    std::fs::write(&path, &edited).unwrap();
    initialize_config(&path, Some(&auth)).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
}
#[test]
fn summary_and_profile_save_keep_schemes_separate_from_timers() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let daemon = format!(
        "{}\n[[planning.schedules]]\nid='morning'\nemulator='MuMu'\ntimes=['07:00']\nmembers=[{{account='a',scheme='daily'}}]\n",
        config::workspace::DEFAULT_CONFIG
    );
    let account = "name='a'\n[fight]\nmedicine=3\n[[schemes]]\nid='daily'\ntasks=['fight']\n";
    let other = account.replace("name='a'", "name='b'");
    std::fs::write(&path, &daemon).unwrap();
    let profiles = root.path().join("profiles");
    std::fs::create_dir(&profiles).unwrap();
    std::fs::write(profiles.join("a.toml"), account).unwrap();
    std::fs::write(profiles.join("b.toml"), &other).unwrap();
    let previous = Snapshot::load(&path).unwrap();
    let summary = assemble_snapshot(&previous, &BTreeSet::new(), |_| None).unwrap();
    let view = &summary["profiles"][0];
    assert_eq!(view["schemes"], view["configuration"]["schemes"]);
    for field in [
        "schedules",
        "scheduleId",
        "scheduleEnabled",
        "times",
        "weekdays",
        "fight",
        "recruit",
        "mall",
        "infrast",
    ] {
        assert!(view.get(field).is_none(), "{field}");
    }
    assert!(
        summary["settings"]["configuration"]
            .get("planning")
            .is_none()
    );
    assert_eq!(summary["planning"]["schedules"][0]["id"], "morning");

    let mut profile = view["configuration"].clone();
    profile["character"] = json!("博士");
    profile["schemes"][0]["core"] = json!({"Fight":{"medicine":0}});
    let edit = full_configuration_save(
        &previous,
        &path,
        "profile.save",
        &json!({
            "originalName": "a", "expected_revision": previous.revision, "profile": profile
        }),
    )
    .unwrap()
    .snapshot;
    let docs = config::workspace::Documents::decode(&edit.content).unwrap();
    assert_eq!(docs.daemon, daemon);
    assert_eq!(docs.accounts["b"], other);
    let saved: config::workspace::Account = toml::from_str(&docs.accounts["a"]).unwrap();
    assert_eq!(saved.character.as_deref(), Some("博士"));
    assert_eq!(
        saved.policy.fight.unwrap()["medicine"].as_integer(),
        Some(3)
    );
    assert_eq!(
        saved.schemes[0].policy.core.get("Fight", "medicine"),
        Some(&json!(0))
    );
}

#[test]
fn settings_edits_preserve_hidden_fields_and_planning() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let docs = config::workspace::Documents {
        daemon: format!(
            "mumu='local-mumu'\nruntime_directory='local-core'\nauth_directory='local-auth'\ntouch_mode='MaaTouch'\n{}\n[[planning.queues]]\nid='rotation'\n",
            config::workspace::DEFAULT_CONFIG
        ),
        accounts: Default::default(),
    };
    let previous = Snapshot::parse(&docs.encode().unwrap(), &path).unwrap();
    let mut settings = toml::from_str::<toml::Table>(&docs.daemon).unwrap();
    let planning = settings.remove("planning").unwrap();
    settings.insert("maintenance".into(), true.into());
    settings.insert("maintenance_time".into(), "12:00".into());
    let edit = full_configuration_save(
        &previous,
        &path,
        "settings.save",
        &json!({
            "settings": settings, "expected_revision": previous.revision
        }),
    )
    .unwrap()
    .snapshot;
    let restored = config::workspace::Documents::decode(&edit.content).unwrap();
    let mut daemon = toml::from_str::<toml::Table>(&restored.daemon).unwrap();
    assert_eq!(daemon.remove("planning"), Some(planning));
    assert_eq!(daemon, settings);
    assert!(edit.config.game_update.enabled);
}
#[test]
fn calendar_writes_check_revision_and_keep_both_views_consistent_on_identity_edits() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let docs = config::workspace::Documents {
        daemon: config::workspace::DEFAULT_CONFIG.into(),
        accounts: [(
            "a".into(),
            "name='a'\nenabled=true\n[[schemes]]\nid='daily'\ntasks=['rewards']".into(),
        )]
        .into(),
    };
    let old = Snapshot::parse(&docs.encode().unwrap(), &path).unwrap();
    let graph = json!({"queues":[{"id":"rotation","accounts":[],"rounds":2}],"schedules":[{"id":"morning","emulator":"MuMu","queue":"rotation","members":[{"account":"a","scheme":"daily"}]}]});
    let params = json!({"expected_revision":old.revision,"planning":graph});
    let updated = full_configuration_save(&old, &path, "planning.save", &params)
        .unwrap()
        .snapshot;
    assert!(matches!(
        full_configuration_save(&updated, &path, "planning.save", &params),
        Err(ApiError {
            code: Code::Conflict,
            ..
        })
    ));
    let read = |s: &Snapshot| {
        config::workspace::Documents::decode(&s.content)
            .unwrap()
            .planning()
            .unwrap()
    };
    assert_eq!(read(&updated).queues[0].accounts, ["a"]);
    let account = json!({"originalName":"a","profile":{"name":"renamed","enabled":true,"schemes":[{"id":"daily","tasks":["rewards"]}]}});
    let renamed = full_configuration_save(&updated, &path, "profile.save", &account)
        .unwrap()
        .snapshot;
    assert_eq!(read(&renamed).schedules[0].members[0].account, "renamed");
    assert_eq!(read(&renamed).queues[0].accounts, ["renamed"]);
    let mut remove =
        json!({"originalName":"renamed","profile":{"name":"renamed","enabled":true,"schemes":[]}});
    assert!(full_configuration_save(&renamed, &path, "profile.save", &remove).is_err());
    remove["detach_removed_schemes"] = json!(true);
    remove["expected_revision"] = json!(renamed.revision);
    let detached = full_configuration_save(&renamed, &path, "profile.save", &remove)
        .unwrap()
        .snapshot;
    assert!(read(&detached).schedules[0].members.is_empty());
    assert_eq!(read(&detached).queues[0].accounts, ["renamed"]);
    let deleted = full_configuration_save(
        &renamed,
        &path,
        "profile.delete",
        &json!({"name":"renamed"}),
    )
    .unwrap()
    .snapshot;
    assert!(read(&deleted).schedules[0].members.is_empty());
    assert!(read(&deleted).queues[0].accounts.is_empty());
}
#[test]
fn scheme_rename_updates_only_its_accounts_assignments() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let docs = config::workspace::Documents {
        daemon: format!("{}\n[[planning.queues]]\nid='共用'\naccounts=['a','b']\n[[planning.schedules]]\nid='早班'\nemulator='MuMu'\nqueue='共用'\nmembers=[{{account='a',scheme='日常'}},{{account='b',scheme='日常'}}]", config::workspace::DEFAULT_CONFIG),
        accounts: ["a","b"].map(|name| (name.to_string(), format!("name='{name}'\n[[schemes]]\nid='日常'\ntasks=['rewards']\n[[schemes]]\nid='空闲'\ntasks=['credit']"))).into(),
    };
    let previous = Snapshot::from_documents(&docs, &path).unwrap();
    let mut edit = json!({"expected_revision":previous.revision,"originalName":"a",
        "scheme_renames":{"日常":"完整"},"profile":{"name":"a","schemes":[{"id":"完整","tasks":["rewards"]},{"id":"空闲","tasks":["credit"]}]}});
    let saved = full_configuration_save(&previous, &path, "profile.save", &edit).unwrap();
    let saved = config::workspace::Documents::decode(&saved.snapshot.content).unwrap();
    let planning = saved.planning().unwrap();
    let members = &planning.schedules[0].members;
    assert_eq!(
        (members[0].account.as_str(), members[0].scheme.as_str()),
        ("a", "完整")
    );
    assert_eq!(
        (members[1].account.as_str(), members[1].scheme.as_str()),
        ("b", "日常")
    );
    assert_eq!(saved.accounts["b"], docs.accounts["b"]);
    for invalid in [
        json!({"未知":"完整"}),
        json!({"日常":"空闲"}),
        json!({"日常":"完整","空闲":"完整"}),
    ] {
        edit["scheme_renames"] = invalid;
        assert!(matches!(
            full_configuration_save(&previous, &path, "profile.save", &edit),
            Err(ApiError {
                code: Code::Conflict,
                ..
            })
        ));
    }
}
#[test]
fn configuration_saves_reject_retired_payloads() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let docs = config::workspace::Documents {
        daemon: format!(
            "{}\n[planning]\nschedules = []",
            config::workspace::DEFAULT_CONFIG
        ),
        accounts: [("a".into(), "name='a'".into())].into(),
    };
    let previous = Snapshot::parse(&docs.encode().unwrap(), &path).unwrap();
    for params in [
        json!({"expectedRevision":previous.revision,"originalName":"a","profile":{"name":"a"}}),
        json!({"originalName":"a","profile":{"name":"a","schedules":[]}}),
        json!({"originalName":"a","profile":{"name":"a","times":"04:00"}}),
        json!({"originalName":"a","profile":{"name":"a","schemes":[{"id":"daily","times":[],"tasks":["fight"]}]}}),
        json!({"originalName":"a","profile":{"name":"a","schemes":[{"id":"daily","name":"旧显示名","tasks":["fight"]}]}}),
        json!({"originalName":"a","profile":{"name":"a","credit":{"shopping":false}}}),
    ] {
        assert!(
            full_configuration_save(&previous, &path, "profile.save", &params).is_err(),
            "{params}"
        );
    }
    let settings: toml::Table = toml::from_str(config::workspace::DEFAULT_CONFIG).unwrap();
    for (field, value) in [
        ("planning", json!({"queues":[]})),
        ("queues", json!([])),
        ("policy_version", json!(1)),
        ("recruit", json!({"refresh":false})),
    ] {
        let mut payload = json!({"settings":settings});
        payload["settings"][field] = value;
        assert!(
            full_configuration_save(&previous, &path, "settings.save", &payload).is_err(),
            "{field}"
        );
    }
}

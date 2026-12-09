use super::*;
pub(super) struct DailyCollections<'a, 'b> {
    pub(super) source: CopilotSource<'a>,
    pub(super) snapshot: &'b mut CopilotSnapshot,
}
impl planner_planning::automatic::CollectionSource for DailyCollections<'_, '_> {
    type Error = Box<dyn std::error::Error + Send + Sync>;
    fn collections(&mut self) -> Result<Vec<planner_planning::copilot::Collection>> {
        *self.snapshot = self.source.collections()?;
        Ok(self.snapshot.collections(&mut Budget::default())?)
    }
    fn ensure_set(&mut self, id: u64) -> Result<&CopilotSnapshot> {
        self.source.fill_sets(self.snapshot, &[id])?;
        Ok(self.snapshot)
    }
    fn standalone(
        &mut self,
        stage: &planner_planning::catalog::StageKey,
        owned: &dyn planner_planning::copilot::OperatorEligibility,
    ) -> Result<Option<planner_planning::copilot::Script>> {
        if let Some(script) = self.snapshot.standalone.get(stage) {
            return Ok(Some(script.clone()));
        }
        let script = self
            .source
            .stage_script(&stage.0, Some(stage.1), owned)?
            .map(|(script, _)| script);
        if let Some(script) = &script {
            self.snapshot
                .standalone
                .insert(stage.clone(), script.clone());
        }
        Ok(script)
    }
}
pub struct CopilotSource<'a> {
    client: &'a dyn Client,
    cancel: &'a Cancellation,
    requests: usize,
    total: usize,
    deadline: Instant,
}
impl<'a> CopilotSource<'a> {
    pub fn new(client: &'a dyn Client, cancel: &'a Cancellation) -> Self {
        Self {
            client,
            cancel,
            requests: 0,
            total: 0,
            deadline: Instant::now() + Duration::from_secs(180),
        }
    }
    fn budget(&self) -> Result<()> {
        check(self.cancel)?;
        if self.requests >= MAX_REQUESTS
            || self.total >= MAX_TOTAL
            || Instant::now() >= self.deadline
        {
            return Err("copilot source budget exhausted".into());
        }
        Ok(())
    }
    pub(super) fn request(&mut self, path: &str, body: Option<Value>) -> Result<Value> {
        self.budget()?;
        let url = format!("{COPILOT_API}{path}");
        let mut request = match body {
            Some(value) => Request::json_post(&url, &value, MAX_RESPONSE as u64)?,
            None => Request::get(&url, MAX_RESPONSE as u64),
        };
        request.required_status = Some(200);
        request.exact_url = true;
        request.identity_encoding = true;
        request.timeout =
            Duration::from_secs(15).min(self.deadline.saturating_duration_since(Instant::now()));
        self.requests += 1;
        let response = self.client.send(&request)?;
        check(self.cancel)?;
        self.total = self
            .total
            .checked_add(response.body.len())
            .ok_or("copilot byte budget overflow")?;
        if response.status != 200
            || response.url != url
            || response.body.len() > MAX_RESPONSE
            || self.total > MAX_TOTAL
        {
            return Err("copilot response status, URL or byte budget invalid".into());
        }
        let value: Value = serde_json::from_slice(&response.body)?;
        if value["status_code"] != 200 || !value["data"].is_object() {
            return Err("copilot API returned invalid envelope".into());
        }
        Ok(value["data"].clone())
    }
    pub fn collections(&mut self) -> Result<CopilotSnapshot> {
        let mut snapshot = CopilotSnapshot::default();
        for page in 1..=20 {
            let response=self.request("/set/query",Some(json!({"page":page,"limit":50,"creator_id":planner_planning::copilot::CREATOR_ID,"only_following":false,"desc":true})))?;
            let more = response["has_next"]
                .as_bool()
                .ok_or("collection pagination flag missing")?;
            let rows = response["data"]
                .as_array()
                .ok_or("collection rows missing")?;
            if more && rows.is_empty() {
                return Err("empty continuing collection page".into());
            }
            snapshot.set_pages.push(response);
            if !more {
                snapshot.collections(&mut Budget::default())?;
                return Ok(snapshot);
            }
        }
        Err("collection pagination incomplete after 20 pages".into())
    }
    pub fn fill_sets(&mut self, snapshot: &mut CopilotSnapshot, ids: &[u64]) -> Result<()> {
        for id in ids {
            if *id == 0 {
                return Err("invalid collection ID".into());
            }
            if snapshot.sets.contains_key(id)
                || snapshot.failures.contains_key(&format!("set:{id}"))
            {
                continue;
            }
            let body = match self.request(&format!("/set/get?id={id}"), None) {
                Ok(value) => value,
                Err(error) => {
                    preserve_cancellation(error.as_ref(), self.cancel)?;
                    self.budget()?;
                    snapshot
                        .failures
                        .insert(format!("set:{id}"), error.to_string());
                    continue;
                }
            };
            let validated = (|| -> Result<Vec<u64>> {
                let values = body["copilot_ids"]
                    .as_array()
                    .filter(|values| {
                        !values.is_empty() && values.len() <= planner_planning::copilot::MAX_SCRIPTS
                    })
                    .ok_or("invalid collection script count")?;
                values
                    .iter()
                    .map(|value| {
                        value
                            .as_u64()
                            .filter(|id| *id > 0)
                            .ok_or_else(|| "invalid collection script ID".into())
                    })
                    .collect()
            })();
            let script_ids = match validated {
                Ok(ids) => ids,
                Err(error) => {
                    snapshot.sets.insert(*id, body);
                    snapshot
                        .failures
                        .insert(format!("set:{id}"), error.to_string());
                    continue;
                }
            };
            snapshot.sets.insert(*id, body);
            for script_id in script_ids {
                if snapshot.scripts.contains_key(&script_id)
                    || snapshot
                        .failures
                        .contains_key(&format!("script:{script_id}"))
                {
                    continue;
                }
                match self.request(&format!("/copilot/get/{script_id}"), None) {
                    Ok(body) => {
                        snapshot.scripts.insert(script_id, body);
                    }
                    Err(error) => {
                        preserve_cancellation(error.as_ref(), self.cancel)?;
                        self.budget()?;
                        snapshot
                            .failures
                            .insert(format!("script:{script_id}"), error.to_string());
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod public_smoke {
    use super::*;
    #[test]
    #[ignore = "explicit read-only public API smoke; requires internet"]
    fn copilot_public_one_page_one_set_one_script() {
        let cancel = Cancellation::new();
        let client = planner_runtime::http::PublicClient::new().unwrap();
        let mut source = CopilotSource::new(&client, &cancel);
        let page=source.request("/set/query",Some(json!({"page":1,"limit":1,"creator_id":"7661","only_following":false,"desc":true}))).unwrap();
        let candidate = page["data"]
            .as_array()
            .unwrap()
            .first()
            .expect("public creator has no sets");
        let creator = &candidate["creator_id"];
        assert!(
            creator.as_str() == Some("7661") || creator.as_u64() == Some(7661),
            "unexpected public creator identity"
        );
        let id = candidate["id"].as_u64().unwrap();
        let set = source.request(&format!("/set/get?id={id}"), None).unwrap();
        let script_id = set["copilot_ids"]
            .as_array()
            .unwrap()
            .first()
            .unwrap()
            .as_u64()
            .unwrap();
        let body = source
            .request(&format!("/copilot/get/{script_id}"), None)
            .unwrap();
        if let Some(author) = body.get("uploader_id") {
            assert!(author.is_string() || author.is_number());
        }
        let document: Value = serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
        planner_planning::copilot::Script {
            id: script_id,
            document,
        }
        .validate()
        .unwrap();
        assert_eq!(source.requests, 3);
    }
}

//! Explicit, read-only smoke test against the production services.
use skland_api::{AuthInfo, ClientOptions};

#[tokio::test]
#[ignore = "requires explicit account credentials and access to production services"]
async fn live_arknights_observation() -> Result<(), String> {
    let path = std::env::var_os("SKLAND_LIVE_AUTH_FILE")
        .ok_or("set SKLAND_LIVE_AUTH_FILE to a private authentication JSON file")?;
    let bytes = std::fs::read(path).map_err(|_| "cannot read authentication file")?;
    let mut value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| "invalid authentication JSON")?;
    // The upstream CLI stores multiple named accounts in auth.json, whereas
    // the daemon stores one AuthInfo per file. Accept either without rewriting it.
    if let Some(name) = std::env::var_os("SKLAND_LIVE_AUTH_NAME") {
        let name = name.to_str().ok_or("invalid authentication profile name")?;
        value = value
            .get_mut(name)
            .ok_or("authentication profile is missing")?
            .take();
    }
    let mut auth: AuthInfo =
        serde_json::from_value(value).map_err(|_| "invalid authentication fields")?;
    let mut client = auth
        .full_auth(ClientOptions::default())
        .await
        .map_err(|error| format!("authentication: {error}"))?;
    let bindings = client
        .binding_list(Some("arknights"))
        .await
        .map_err(|error| format!("bindings: {error}"))?;
    if bindings.is_empty() {
        return Err("no Arknights characters bound".into());
    }
    for binding in &bindings {
        let info = client
            .load_character("live-test", binding)
            .await
            .map_err(|error| format!("character data: {error}"))?;
        info.inventory()
            .map_err(|error| format!("inventory: {error}"))?;
        info.depot().map_err(|error| format!("depot: {error}"))?;
        info.overview(client.now())
            .map_err(|error| format!("overview: {error}"))?;
    }
    Ok(())
}

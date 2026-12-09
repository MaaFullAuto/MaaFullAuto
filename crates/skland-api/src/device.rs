//! Port of the upstream Shumei browser fingerprint exchange (MIT; see notices).
use crate::{Error, Result};
use aes::Aes128;
use base64::{Engine, engine::general_purpose::STANDARD};
use cipher::{BlockEncrypt, BlockEncryptMut, KeyInit, KeyIvInit, block_padding::NoPadding};
use des::Des;
use flate2::{Compression, GzBuilder};
use md5::{Digest, Md5};
use rsa::{Pkcs1v15Encrypt, RsaPublicKey, pkcs8::DecodePublicKey};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Write,
    sync::OnceLock,
    time::{Duration, Instant},
};
use uuid::Uuid;
fn md5(v: impl AsRef<[u8]>) -> String {
    hex::encode(Md5::digest(v.as_ref()))
}
/// Python's JSON layout is retained for the compressed browser object.
fn spaced_json(v: &Value) -> String {
    match v {
        Value::Object(m) => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!("{}: {}", serde_json::to_string(k).unwrap(), spaced_json(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(spaced_json).collect::<Vec<_>>().join(", ")
        ),
        _ => v.to_string(),
    }
}
pub fn des_encrypt(value: &str, key: &[u8]) -> Result<String> {
    let cipher = Des::new_from_slice(key).map_err(|_| Error::Crypto("DES key"))?;
    let mut bytes = value.as_bytes().to_vec();
    bytes.resize((bytes.len() / 8 + 1) * 8, 0);
    for chunk in bytes.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(cipher::generic_array::GenericArray::from_mut_slice(chunk));
    }
    Ok(STANDARD.encode(bytes))
}
pub fn aes_encrypt(value: &[u8], key: &[u8]) -> Result<String> {
    let mut bytes = value.to_vec();
    bytes.resize((bytes.len() / 16 + 1) * 16, 0);
    let len = bytes.len();
    let cipher = cbc::Encryptor::<Aes128>::new_from_slices(key, b"0102030405060708")
        .map_err(|_| Error::Crypto("AES key"))?;
    cipher
        .encrypt_padded_mut::<NoPadding>(&mut bytes, len)
        .map_err(|_| Error::Crypto("AES padding"))?;
    Ok(hex::encode(bytes))
}
fn tn(v: &Value) -> Result<String> {
    let m = v
        .as_object()
        .ok_or_else(|| Error::Data("device browser object".into()))?;
    let mut keys: Vec<_> = m.keys().collect();
    keys.sort();
    let mut result = String::new();
    for key in keys {
        let value = &m[key];
        result.push_str(&match value {
            Value::Number(n) => (n
                .as_i64()
                .ok_or_else(|| Error::Data("device numeric field".into()))?
                * 10000)
                .to_string(),
            Value::Object(_) => tn(value)?,
            Value::String(s) => s.clone(),
            _ => return Err(Error::Data("device field type".into())),
        });
    }
    Ok(result)
}
/// Constructs the complete encrypted device profile. Random UUIDs and RSA
/// padding are fresh for each exchange; time is supplied by the caller.
pub fn device_payload(now: i64) -> Result<Value> {
    let cfg: Value = serde_json::from_str(include_str!("device_rules.json"))?;
    let config = &cfg["SM_CONFIG"];
    let uid = Uuid::new_v4().to_string();
    let private_id = md5(&uid)[..16].to_owned();
    let key = RsaPublicKey::from_public_key_der(
        &STANDARD
            .decode(config["publicKey"].as_str().unwrap())
            .map_err(|_| Error::Crypto("public key encoding"))?,
    )
    .map_err(|_| Error::Crypto("public key"))?;
    let ep = key
        .encrypt(&mut rand::thread_rng(), Pkcs1v15Encrypt, uid.as_bytes())
        .map_err(|_| Error::Crypto("RSA"))?;
    let date = chrono::DateTime::from_timestamp(now, 0)
        .ok_or_else(|| Error::Data("device clock".into()))?
        .with_timezone(&chrono::Local)
        .format("%Y%m%d%H%M%S")
        .to_string();
    let v = format!("{}{}00", date, md5(Uuid::new_v4().to_string()));
    let smid = format!("{}{}0", v, &md5(format!("smsk_web_{v}"))[..14]);
    let mut browser = cfg["BROWSER_ENV"].clone();
    let m = browser.as_object_mut().unwrap();
    for (k, v) in [
        ("vpw", json!(Uuid::new_v4().to_string())),
        ("svm", json!(now * 1000)),
        ("trees", json!(Uuid::new_v4().to_string())),
        ("pmf", json!(now * 1000)),
        ("protocol", json!(102)),
        ("organization", config["organization"].clone()),
        ("appId", json!("default")),
        ("os", json!("web")),
        ("version", json!("3.0.0")),
        ("sdkver", json!("3.0.0")),
        ("box", json!("")),
        ("rtype", json!("all")),
        ("smid", json!(smid)),
        ("subVersion", json!("1.0.0")),
        ("time", json!(0)),
    ] {
        m.insert(k.into(), v);
    }
    let hash = md5(tn(&browser)?);
    browser
        .as_object_mut()
        .unwrap()
        .insert("tn".into(), json!(hash));
    let mut obfuscated = serde_json::Map::new();
    for (k, v) in browser.as_object().unwrap() {
        if let Some(rule) = cfg["DES_RULE"].get(k) {
            let name = rule["obfuscated_name"].as_str().unwrap();
            let value = if rule["is_encrypt"] == 1 {
                let text = v
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| v.to_string());
                json!(des_encrypt(
                    &text,
                    rule["key"].as_str().unwrap().as_bytes()
                )?)
            } else {
                v.clone()
            };
            obfuscated.insert(name.into(), value);
        } else {
            obfuscated.insert(k.clone(), v.clone());
        }
    }
    let mut gz = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::new(2));
    gz.write_all(spaced_json(&Value::Object(obfuscated)).as_bytes())?;
    let data = aes_encrypt(
        STANDARD.encode(gz.finish()?).as_bytes(),
        private_id.as_bytes(),
    )?;
    Ok(
        json!({"appId":"default","compress":2,"data":data,"encode":5,"ep":STANDARD.encode(ep),"organization":config["organization"],"os":"web"}),
    )
}
pub async fn fetch_device_id(http: &reqwest::Client, endpoint: &str, now: i64) -> Result<String> {
    let response = http
        .post(endpoint)
        .timeout(std::time::Duration::from_secs(10))
        .json(&device_payload(now)?)
        .send()
        .await?
        .error_for_status()?;
    let response = crate::bounded_json(response, 1024 * 1024).await?;
    if response["code"].as_i64() != Some(1100) {
        return Err(Error::Data("device service rejected fingerprint".into()));
    }
    let id = response["detail"]["deviceId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Error::Data("detail.deviceId".into()))?;
    Ok(format!("B{id}"))
}

const DEVICE_ID_TTL: Duration = Duration::from_secs(12 * 3600);

fn device_id_cache() -> &'static tokio::sync::Mutex<HashMap<String, (String, Instant)>> {
    static CACHE: OnceLock<tokio::sync::Mutex<HashMap<String, (String, Instant)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

/// Process-wide TTL cache keyed by device endpoint, coalescing concurrent fetches
/// (e.g. midnight check-in + gacha upload bursts inside the long-running daemon).
pub(crate) async fn cached_device_id(
    http: &reqwest::Client,
    endpoint: &str,
    now: i64,
) -> Result<String> {
    let mut guard = device_id_cache().lock().await;
    if let Some((id, fetched_at)) = guard.get(endpoint)
        && fetched_at.elapsed() < DEVICE_ID_TTL
    {
        return Ok(id.clone());
    }
    let mut last_err = None;
    for attempt in 0..3u64 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(attempt)).await;
        }
        match fetch_device_id(http, endpoint, now).await {
            Ok(id) => {
                guard.insert(endpoint.to_owned(), (id.clone(), Instant::now()));
                return Ok(id);
            }
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap())
}

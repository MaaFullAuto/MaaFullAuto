//! Bounded response transport with header checks before any body read.
use crate::{Error, Result};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    time::Duration,
};
#[derive(Debug, Clone)]
pub enum Method {
    Get,
    Post,
}
#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub body: Option<Vec<u8>>,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub max_body: u64,
    pub timeout: Duration,
    pub headers_only: bool,
    pub required_status: Option<u16>,
    pub exact_url: bool,
    pub identity_encoding: bool,
}
impl Request {
    pub fn get(url: &str, max_body: u64) -> Self {
        Self {
            method: Method::Get,
            body: None,
            url: url.into(),
            headers: BTreeMap::new(),
            max_body,
            timeout: Duration::from_secs(20),
            headers_only: false,
            required_status: None,
            exact_url: false,
            identity_encoding: false,
        }
    }
    pub fn json_post(url: &str, body: &serde_json::Value, max_body: u64) -> Result<Self> {
        let body = serde_json::to_vec(body)?;
        if body.len() > 4 * 1024 * 1024 {
            return Err(Error::Invalid("HTTP JSON request exceeds 4 MiB".into()));
        }
        let mut request = Self::get(url, max_body);
        request.method = Method::Post;
        request.body = Some(body);
        request
            .headers
            .insert("Content-Type".into(), "application/json".into());
        Ok(request)
    }
}
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}
impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}
pub trait Client: Send + Sync {
    fn send(&self, request: &Request) -> Result<Response>;
    fn core_release_ranges(&self) -> bool {
        false
    }
    fn download(&self, request: &Request, output: &mut dyn Write) -> Result<Response> {
        let mut response = self.send(request)?;
        output.write_all(&response.body)?;
        response.body.clear();
        Ok(response)
    }
}
pub struct PublicClient {
    client: reqwest::blocking::Client,
}
impl PublicClient {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: reqwest::blocking::Client::builder()
                // Other workspace users enable reqwest decoders. Keep asset,
                // APK Range and raw-cache byte semantics independent of Cargo
                // feature unification, and validate encoding before body reads.
                .no_gzip()
                .no_brotli()
                .no_deflate()
                .no_zstd()
                .user_agent("maa-fullauto")
                .https_only(true)
                .redirect(reqwest::redirect::Policy::limited(8))
                .connect_timeout(Duration::from_secs(10))
                .build()?,
        })
    }
    fn stream(&self, request: &Request, output: &mut dyn Write) -> Result<Response> {
        if request
            .body
            .as_ref()
            .is_some_and(|b| b.len() > 4 * 1024 * 1024)
            || matches!(request.method, Method::Get) && request.body.is_some()
        {
            return Err(Error::Invalid(
                "invalid or oversized HTTP request body".into(),
            ));
        }
        let method = match request.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
        };
        let mut builder = self
            .client
            .request(method, &request.url)
            .timeout(request.timeout);
        if let Some(body) = &request.body {
            builder = builder.body(body.clone());
        }
        for (key, value) in &request.headers {
            builder = builder.header(key, value);
        }
        let mut response = builder.send()?;
        let status = response.status().as_u16();
        let url = response.url().as_str().to_owned();
        let headers = response
            .headers()
            .iter()
            .map(|(k, v)| {
                Ok((
                    k.as_str().into(),
                    v.to_str()
                        .map_err(|_| Error::Invalid("non-text HTTP header".into()))?
                        .into(),
                ))
            })
            .collect::<Result<BTreeMap<String, String>>>()?;
        let result = Response {
            status,
            url,
            headers,
            body: Vec::new(),
        };
        if request
            .required_status
            .is_some_and(|wanted| wanted != status)
            || (request.exact_url && result.url != request.url)
            || (request.identity_encoding
                && result
                    .header("Content-Encoding")
                    .is_some_and(|v| v != "identity"))
        {
            return Err(Error::Invalid(
                "HTTP range status, URL or encoding changed; body not consumed".into(),
            ));
        }
        if request.headers_only || status == 304 {
            return Ok(result);
        }
        // Reqwest derives content_length from the *remaining* body size hint.
        // Freeze it before reading; after EOF that hint can legitimately be 0.
        let expected_length = response.content_length();
        if let Some(expected) = expected_length.filter(|n| *n > request.max_body) {
            return Err(Error::Invalid(format!(
                "HTTP declared body exceeds budget ({expected}>{})",
                request.max_body
            )));
        }
        let mut block = [0; 65536];
        let mut count = 0;
        loop {
            let n = response.read(&mut block)?;
            if n == 0 {
                break;
            }
            count += n as u64;
            if count > request.max_body {
                return Err(Error::Invalid(format!(
                    "HTTP body exceeds budget ({count}>{})",
                    request.max_body
                )));
            }
            output.write_all(&block[..n])?;
        }
        if expected_length.is_some_and(|expected| expected != count) {
            return Err(Error::Invalid("HTTP content length mismatch".into()));
        }
        Ok(result)
    }
}
impl Client for PublicClient {
    fn core_release_ranges(&self) -> bool {
        true
    }
    fn send(&self, request: &Request) -> Result<Response> {
        let mut bytes = Vec::new();
        let mut response = self.stream(request, &mut bytes)?;
        response.body = bytes;
        Ok(response)
    }
    fn download(&self, request: &Request, output: &mut dyn Write) -> Result<Response> {
        self.stream(request, output)
    }
}
pub fn same_origin(url: &str, origin: &str) -> Result<bool> {
    let url = reqwest::Url::parse(url).map_err(|_| Error::Invalid("invalid URL".into()))?;
    let origin =
        reqwest::Url::parse(origin).map_err(|_| Error::Invalid("invalid origin".into()))?;
    Ok(url.origin() == origin.origin() && url.username().is_empty() && url.password().is_none())
}

#[cfg(test)]
mod transport_tests {
    use super::*;
    fn local_response(bytes: &[u8], budget: u64, identity: bool) -> Result<Response> {
        use std::{io::Read, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let bytes = bytes.to_vec();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = vec![];
            let mut byte = [0];
            while request.len() < 16384 && socket.read(&mut byte).unwrap_or(0) > 0 {
                request.push(byte[0]);
                if request.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let _ = socket.write_all(&bytes);
        });
        // Plain HTTP is restricted to this private loopback transport fixture.
        let client = PublicClient {
            client: reqwest::blocking::Client::builder()
                .no_gzip()
                .no_brotli()
                .no_deflate()
                .no_zstd()
                .no_proxy()
                .connect_timeout(Duration::from_secs(3))
                .timeout(Duration::from_secs(3))
                .build()?,
        };
        let mut request = Request::get(&format!("http://{address}/body"), budget);
        request.required_status = Some(200);
        request.identity_encoding = identity;
        let result = client.send(&request);
        server.join().unwrap();
        result
    }
    #[test]
    fn freezes_known_length_before_reading_instead_of_using_eof_size_hint() {
        let body = vec![42; 100000];
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend(&body);
        assert_eq!(local_response(&response, 100000, false).unwrap().body, body);
    }
    #[test]
    fn chunked_reads_are_bounded_and_do_not_require_a_length_after_eof() {
        assert_eq!(local_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n4\r\ndata\r\n0\r\n\r\n",4,false).unwrap().body,b"data");
        assert!(local_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\ndata!\r\n0\r\n\r\n",4,false).is_err());
    }
    #[test]
    fn short_body_oversized_declared_length_and_wrong_identity_encoding_fail() {
        assert!(
            local_response(
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nabc",
                10,
                false
            )
            .is_err()
        );
        assert!(
            local_response(
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nabcde",
                4,
                false
            )
            .is_err()
        );
        let error=local_response(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nContent-Encoding: gzip\r\nConnection: close\r\n\r\nabc",10,true).unwrap_err();
        assert!(error.to_string().contains("encoding changed"));
    }
}

#[cfg(test)]
mod post_transport_test {
    use super::*;
    #[test]
    fn json_post_sends_exact_bounded_wire_body_and_preserves_response_checks() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let expected = serde_json::json!({"page":1,"limit":50,"creator_id":"7661","only_following":false,"desc":true});
        let expected_wire = serde_json::to_vec(&expected).unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut headers = vec![];
            let mut byte = [0];
            while !headers.ends_with(b"\r\n\r\n") {
                assert!(headers.len() < 16384);
                socket.read_exact(&mut byte).unwrap();
                headers.push(byte[0]);
            }
            let headers = String::from_utf8(headers).unwrap().to_ascii_lowercase();
            assert!(headers.starts_with("post /query http/1.1\r\n"));
            assert!(headers.contains("content-type: application/json\r\n"));
            assert!(headers.contains(&format!("content-length: {}\r\n", expected_wire.len())));
            let mut body = vec![0; expected_wire.len()];
            socket.read_exact(&mut body).unwrap();
            assert_eq!(body, expected_wire);
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
        });
        let client = PublicClient {
            client: reqwest::blocking::Client::builder()
                .no_proxy()
                .no_gzip()
                .no_brotli()
                .no_deflate()
                .no_zstd()
                .build()
                .unwrap(),
        };
        let mut request =
            Request::json_post(&format!("http://{address}/query"), &expected, 2).unwrap();
        request.required_status = Some(200);
        request.exact_url = true;
        assert_eq!(client.send(&request).unwrap().body, b"{}");
        server.join().unwrap();
        assert!(
            Request::json_post(
                "https://example.invalid",
                &serde_json::Value::String("x".repeat(4 * 1024 * 1024)),
                2
            )
            .is_err()
        );
    }
}

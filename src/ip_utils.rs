use hickory_resolver::proto::rr::RData;
use hickory_resolver::Resolver;
use igd_next::search_gateway;
use igd_next::SearchOptions;
use log::{info, warn};
use native_tls::TlsConnector;
use reqwest::Client;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::error::Error;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

const UNIFI_ADDR: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)), 443);
const UNIFI_HOST: &str = "192.168.1.1";
const WAN_NAMES: [&str; 3] = ["wan1", "wan2", "wan3"];
const CONSOLE_TYPE_PREFIXES: [&str; 5] = ["udm", "udr", "uxg", "ugw", "ucg"];
const MAX_RESPONSE: usize = 8 * 1024 * 1024;
const PUBLIC_IP_URL: &str = "https://api.ipify.org";

pub async fn get_domain_ip(domain: &str) -> Result<String, Box<dyn Error>> {
    let resolver = Resolver::builder_tokio()?.build()?;

    let lookup = resolver.ipv4_lookup(domain).await?;
    let ipv4 = lookup.answers().iter().find_map(|r| match &r.data {
        RData::A(a) => Some(Ipv4Addr::from(*a)),
        _ => None,
    });

    match ipv4 {
        Some(ip) => Ok(ip.to_string()),
        None => Err(Box::from(format!(
            "Could not resolve {domain} to IP address."
        ))),
    }
}

pub async fn get_actual_ip(
    api_key: &str,
    cert_sha256: Option<&str>,
) -> Result<String, Box<dyn Error>> {
    let api_key = api_key.trim();
    if api_key.is_empty() {
        info!("UniFi API key is not set, using UPnP");
        return public_ipv4_without_unifi().await;
    }

    // A configured key is the only accepted source. UPnP stays available
    // when no key is set, and is not a fallback for a console that did not answer.
    let ip = unifi_wan_ip(api_key, cert_sha256)
        .await
        .map_err(|err| -> Box<dyn Error> {
            match err {
                UnifiFailure::Unavailable(reason) | UnifiFailure::Rejected(reason) => reason.into(),
            }
        })?;
    parse_public_ipv4(&ip)
}

async fn public_ipv4_without_unifi() -> Result<String, Box<dyn Error>> {
    match igd_external_ip() {
        Ok(ip) => match parse_public_ipv4(&ip) {
            Ok(ip) => Ok(ip),
            Err(err) => {
                warn!("UPnP lookup failed: {err}");
                http_external_ip().await
            }
        },
        Err(err) => {
            warn!("UPnP lookup failed: {err}");
            http_external_ip().await
        }
    }
}

async fn unifi_wan_ip(api_key: &str, cert_sha256: Option<&str>) -> Result<String, UnifiFailure> {
    let sites = unifi_get(api_key, "/proxy/network/integration/v1/sites", cert_sha256).await?;
    let site_id = first_site_id(&sites)?;

    let devices = unifi_get(
        api_key,
        &format!("/proxy/network/integration/v1/sites/{site_id}/devices?limit=200"),
        cert_sha256,
    )
    .await?;
    let Some(gateway) = find_gateway(&devices)? else {
        let stat = unifi_get(
            api_key,
            "/proxy/network/api/s/default/stat/device",
            cert_sha256,
        )
        .await?;
        return wan_from_stat(&stat);
    };

    let details = unifi_get(
        api_key,
        &format!(
            "/proxy/network/integration/v1/sites/{site_id}/devices/{}",
            gateway.id
        ),
        cert_sha256,
    )
    .await?;
    if let Some((wan, ip)) = wan_ipv4_in_body(&details) {
        info!("Using {wan} address {ip}");
        return Ok(ip.to_string());
    }

    let stat = unifi_get(
        api_key,
        "/proxy/network/api/s/default/stat/device",
        cert_sha256,
    )
    .await?;
    let device = stat_gateway(&stat, &gateway.mac).ok_or_else(|| {
        UnifiFailure::Unavailable(format!(
            "UniFi device {} has no WAN address and was not found in stat/device",
            gateway.id
        ))
    })?;
    match first_wan_ipv4(device) {
        Some((wan, ip)) => {
            info!("Using {wan} address {ip}");
            Ok(ip.to_string())
        }
        None => Err(UnifiFailure::Unavailable(
            "No IPv4 address on WAN1, WAN2, or WAN3".into(),
        )),
    }
}

fn igd_external_ip() -> Result<String, Box<dyn Error>> {
    let gateway = search_gateway(SearchOptions::default())?;
    let ip = gateway.get_external_ip()?;
    if !ip.is_ipv4() {
        return Err("Ipv6 is not yet supported.".into());
    }
    info!("Using UPnP address {ip}");
    Ok(ip.to_string())
}

async fn http_external_ip() -> Result<String, Box<dyn Error>> {
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .https_only(true)
        .build()?;
    let body = client
        .get(PUBLIC_IP_URL)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let ip = parse_public_ipv4(body.trim())?;
    info!("Using HTTPS address {ip}");
    Ok(ip)
}

fn parse_public_ipv4(text: &str) -> Result<String, Box<dyn Error>> {
    let addr: Ipv4Addr = text
        .parse()
        .map_err(|_| format!("Public IP lookup returned an unreadable address: {text}"))?;
    if !is_public_ipv4(addr) {
        return Err(format!("Public IP lookup returned a non-public address: {addr}").into());
    }
    Ok(addr.to_string())
}

fn is_public_ipv4(addr: Ipv4Addr) -> bool {
    if addr.is_unspecified()
        || addr.is_loopback()
        || addr.is_broadcast()
        || addr.is_multicast()
        || addr.is_link_local()
    {
        return false;
    }
    let octets = addr.octets();
    if octets[0] == 10 {
        return false;
    }
    if octets[0] == 172 && (16..=31).contains(&octets[1]) {
        return false;
    }
    if octets[0] == 192 && octets[1] == 168 {
        return false;
    }
    // Carrier-grade NAT, RFC 6598.
    if octets[0] == 100 && (64..=127).contains(&octets[1]) {
        return false;
    }
    true
}

#[derive(Debug)]
enum UnifiFailure {
    Unavailable(String),
    Rejected(String),
}

struct GatewayRef {
    id: String,
    mac: String,
}

async fn unifi_get(
    api_key: &str,
    path: &str,
    cert_sha256: Option<&str>,
) -> Result<Value, UnifiFailure> {
    if api_key.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(UnifiFailure::Rejected(
            "UniFi API key contains a control character".into(),
        ));
    }
    if !path.starts_with('/') || path.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(UnifiFailure::Rejected(
            "UniFi API path is not a single absolute path".into(),
        ));
    }

    let api_key = api_key.to_string();
    let request_path = path.to_string();
    let cert_sha256 = cert_sha256.map(str::to_string);
    let (status, body) = tokio::task::spawn_blocking(move || {
        unifi_exchange(&api_key, &request_path, cert_sha256.as_deref())
    })
    .await
    .map_err(|err| UnifiFailure::Unavailable(format!("UniFi request task failed: {err}")))??;

    // The console is addressed by IP. A redirect would send the API key somewhere else.
    if (300..400).contains(&status) {
        return Err(UnifiFailure::Rejected(format!(
            "UniFi API {path} returned {status}; refusing to follow a redirect with the API key"
        )));
    }
    if status == 401 || status == 403 {
        return Err(UnifiFailure::Rejected(format!(
            "UniFi API {path} returned {status}: {body}"
        )));
    }
    if !(200..300).contains(&status) {
        return Err(UnifiFailure::Unavailable(format!(
            "UniFi API {path} returned {status}: {body}"
        )));
    }
    serde_json::from_str(&body).map_err(|err| {
        UnifiFailure::Unavailable(format!("UniFi API {path} returned invalid JSON: {err}"))
    })
}

fn unifi_exchange(
    api_key: &str,
    path: &str,
    cert_sha256: Option<&str>,
) -> Result<(u16, String), UnifiFailure> {
    let tcp = TcpStream::connect_timeout(&UNIFI_ADDR, Duration::from_secs(10)).map_err(|err| {
        UnifiFailure::Unavailable(format!("UniFi API {path} failed to connect: {err}"))
    })?;
    tcp.set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|err| UnifiFailure::Unavailable(format!("UniFi API {path} failed: {err}")))?;
    tcp.set_write_timeout(Some(Duration::from_secs(10)))
        .map_err(|err| UnifiFailure::Unavailable(format!("UniFi API {path} failed: {err}")))?;

    // The console certificate is self-signed and named for the console, not for this IP.
    // The handshake is accepted only so the leaf can be compared with the stored pin.
    // The API key is written after that comparison succeeds.
    let connector = TlsConnector::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .build()
        .map_err(|err| UnifiFailure::Unavailable(format!("UniFi TLS setup failed: {err}")))?;
    let mut stream = connector.connect(UNIFI_HOST, tcp).map_err(|err| {
        UnifiFailure::Unavailable(format!("UniFi API {path} TLS handshake failed: {err}"))
    })?;
    let certificate = stream
        .peer_certificate()
        .map_err(|err| UnifiFailure::Unavailable(format!("UniFi API {path} failed: {err}")))?
        .ok_or_else(|| {
            UnifiFailure::Rejected(format!("UniFi API {path} presented no certificate"))
        })?;
    let der = certificate.to_der().map_err(|err| {
        UnifiFailure::Unavailable(format!(
            "UniFi API {path} failed to read the certificate: {err}"
        ))
    })?;
    enforce_pin(&der, cert_sha256)?;

    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {UNIFI_HOST}\r\nX-API-KEY: {api_key}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(|err| {
        UnifiFailure::Unavailable(format!("UniFi API {path} failed while sending: {err}"))
    })?;

    let mut raw = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        if http_message_complete(&raw)? {
            break;
        }
        if raw.len() >= MAX_RESPONSE {
            return Err(UnifiFailure::Unavailable(format!(
                "UniFi API {path} response exceeded {MAX_RESPONSE} bytes"
            )));
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) && http_message_complete(&raw)? =>
            {
                break;
            }
            Err(err) => {
                return Err(UnifiFailure::Unavailable(format!(
                    "UniFi API {path} failed while reading the body: {err}"
                )));
            }
        }
    }
    parse_http_response(&raw)
}

fn enforce_pin(der: &[u8], expected: Option<&str>) -> Result<(), UnifiFailure> {
    let fingerprint = hex_sha256(der);
    let Some(expected) = expected.map(str::trim).filter(|value| !value.is_empty()) else {
        return Err(UnifiFailure::Rejected(format!(
            "UniFi certificate at {UNIFI_HOST} is sha256 {fingerprint}. Refusing to send the API key until general.unifi_cert_sha256 is that fingerprint, after you confirm it on the console."
        )));
    };
    if !is_sha256_hex(expected) {
        return Err(UnifiFailure::Rejected(
            "general.unifi_cert_sha256 must be 64 hexadecimal characters".into(),
        ));
    }
    if expected.eq_ignore_ascii_case(&fingerprint) {
        Ok(())
    } else {
        Err(UnifiFailure::Rejected(format!(
            "UniFi certificate at {UNIFI_HOST} is sha256 {fingerprint}, which does not match general.unifi_cert_sha256. Refusing to send the API key."
        )))
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn http_message_complete(raw: &[u8]) -> Result<bool, UnifiFailure> {
    let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
        return Ok(false);
    };
    let body = &raw[split + 4..];
    match response_framing(&raw[..split])? {
        ResponseFraming::Chunked => chunked_body_complete(body),
        ResponseFraming::ContentLength(len) => Ok(body.len() >= len),
        ResponseFraming::UntilClose => Ok(false),
    }
}

enum ResponseFraming {
    Chunked,
    ContentLength(usize),
    UntilClose,
}

fn response_framing(headers: &[u8]) -> Result<ResponseFraming, UnifiFailure> {
    let header_text = String::from_utf8_lossy(headers);
    let mut chunked = false;
    let mut content_length = None;
    for line in header_text.lines().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = Some(value.trim().parse::<usize>().map_err(|_| {
                UnifiFailure::Unavailable("UniFi API returned an unreadable content length".into())
            })?);
        }
    }
    if chunked {
        Ok(ResponseFraming::Chunked)
    } else if let Some(len) = content_length {
        Ok(ResponseFraming::ContentLength(len))
    } else {
        Ok(ResponseFraming::UntilClose)
    }
}

fn chunked_body_complete(body: &[u8]) -> Result<bool, UnifiFailure> {
    match decode_chunked(body) {
        Ok(_) => Ok(true),
        Err(UnifiFailure::Unavailable(reason)) if reason.contains("truncated") => Ok(false),
        Err(err) => Err(err),
    }
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, String), UnifiFailure> {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| {
            UnifiFailure::Unavailable("UniFi API returned an incomplete response".into())
        })?;
    let header_text = String::from_utf8_lossy(&raw[..split]);
    let status_line = header_text.lines().next().unwrap_or("");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| {
            UnifiFailure::Unavailable(format!(
                "UniFi API returned an unreadable status: {status_line}"
            ))
        })?;

    let mut body = raw[split + 4..].to_vec();
    match response_framing(&raw[..split])? {
        ResponseFraming::Chunked => body = decode_chunked(&body)?,
        ResponseFraming::ContentLength(len) => {
            if body.len() < len {
                return Err(UnifiFailure::Unavailable(
                    "UniFi API returned a truncated body".into(),
                ));
            }
            body.truncate(len);
        }
        ResponseFraming::UntilClose => {}
    }
    let body = String::from_utf8(body).map_err(|err| {
        UnifiFailure::Unavailable(format!(
            "UniFi API returned a body that is not UTF-8: {err}"
        ))
    })?;
    Ok((status, body))
}

fn decode_chunked(mut rest: &[u8]) -> Result<Vec<u8>, UnifiFailure> {
    let mut out = Vec::new();
    loop {
        let line_end = rest
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| {
                UnifiFailure::Unavailable("UniFi API returned a truncated chunked body".into())
            })?;
        let line = std::str::from_utf8(&rest[..line_end]).map_err(|_| {
            UnifiFailure::Unavailable("UniFi API returned an unreadable chunk size".into())
        })?;
        let size = chunk_size(line)?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        let Some(needed) = size.checked_add(2) else {
            return Err(UnifiFailure::Unavailable(
                "UniFi API returned a chunk that is too large".into(),
            ));
        };
        if rest.len() < needed {
            return Err(UnifiFailure::Unavailable(
                "UniFi API returned a truncated chunked body".into(),
            ));
        }
        if out.len().saturating_add(size) > MAX_RESPONSE {
            return Err(UnifiFailure::Unavailable(
                "UniFi API returned a chunk that is too large".into(),
            ));
        }
        out.extend_from_slice(&rest[..size]);
        if &rest[size..size + 2] != b"\r\n" {
            return Err(UnifiFailure::Unavailable(
                "UniFi API returned a malformed chunked body".into(),
            ));
        }
        rest = &rest[size + 2..];
    }
}

fn chunk_size(line: &str) -> Result<usize, UnifiFailure> {
    let size_text = line.split(';').next().unwrap_or("").trim();
    if size_text.is_empty()
        || size_text.len() > 7
        || !size_text.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(UnifiFailure::Unavailable(
            "UniFi API returned an unreadable chunk size".into(),
        ));
    }
    let size = usize::from_str_radix(size_text, 16).map_err(|_| {
        UnifiFailure::Unavailable("UniFi API returned an unreadable chunk size".into())
    })?;
    if size > MAX_RESPONSE {
        return Err(UnifiFailure::Unavailable(
            "UniFi API returned a chunk that is too large".into(),
        ));
    }
    Ok(size)
}

fn first_site_id(body: &Value) -> Result<String, UnifiFailure> {
    body.get("data")
        .and_then(Value::as_array)
        .and_then(|sites| sites.first())
        .and_then(|site| site.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| UnifiFailure::Unavailable("UniFi API returned no site".into()))
}

fn find_gateway(body: &Value) -> Result<Option<GatewayRef>, UnifiFailure> {
    let devices = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| UnifiFailure::Unavailable("UniFi API returned no devices".into()))?;
    for device in devices {
        let is_gateway = device
            .get("features")
            .and_then(Value::as_array)
            .is_some_and(|features| {
                features
                    .iter()
                    .any(|feature| feature.as_str() == Some("gateway"))
            });
        if !is_gateway {
            continue;
        }
        let id = device
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| UnifiFailure::Unavailable("Gateway device has no id".into()))?;
        let mac = device
            .get("macAddress")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return Ok(Some(GatewayRef {
            id: id.to_string(),
            mac,
        }));
    }
    Ok(None)
}

fn wan_from_stat(body: &Value) -> Result<String, UnifiFailure> {
    let devices = body
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| UnifiFailure::Unavailable("UniFi stat/device returned no devices".into()))?;
    let mut saw_console = false;
    for device in devices {
        if !is_console(device) {
            continue;
        }
        saw_console = true;
        if let Some((wan, ip)) = first_wan_ipv4(device) {
            info!("Using {wan} address {ip}");
            return Ok(ip.to_string());
        }
    }
    if !saw_console {
        return Err(UnifiFailure::Unavailable(
            "UniFi stat/device has no console with a WAN address".into(),
        ));
    }
    Err(UnifiFailure::Unavailable(
        "No IPv4 address on WAN1, WAN2, or WAN3".into(),
    ))
}

fn is_console(device: &Value) -> bool {
    let kind = device
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if CONSOLE_TYPE_PREFIXES
        .iter()
        .any(|prefix| kind.starts_with(prefix))
    {
        return true;
    }
    let model = device
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    model.contains("dream") || model.contains("gateway")
}

fn stat_gateway<'a>(body: &'a Value, mac: &str) -> Option<&'a Value> {
    let want = mac.to_ascii_lowercase();
    body.get("data")?.as_array()?.iter().find(|device| {
        device
            .get("mac")
            .and_then(Value::as_str)
            .is_some_and(|found| found.to_ascii_lowercase() == want)
    })
}

fn wan_ipv4_in_body(body: &Value) -> Option<(&'static str, Ipv4Addr)> {
    first_wan_ipv4(body).or_else(|| body.get("data").and_then(first_wan_ipv4))
}

fn first_wan_ipv4(device: &Value) -> Option<(&'static str, Ipv4Addr)> {
    WAN_NAMES.into_iter().find_map(|name| {
        let ip = device.get(name).and_then(wan_ipv4)?;
        Some((name, ip))
    })
}

fn wan_ipv4(wan: &Value) -> Option<Ipv4Addr> {
    if wan.get("up").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let text = wan.get("ip")?.as_str()?.trim();
    let addr: Ipv4Addr = text.parse().ok()?;
    if addr.is_unspecified() {
        None
    } else {
        Some(addr)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        decode_chunked, enforce_pin, first_wan_ipv4, hex_sha256, http_message_complete,
        parse_http_response, parse_public_ipv4, wan_from_stat, UnifiFailure,
    };
    use serde_json::json;

    #[test]
    fn wan2_is_used_when_wan1_has_no_ipv4() {
        let device = json!({
            "wan1": {"ip": ""},
            "wan2": {"ip": "203.0.113.5"},
            "wan3": {"ip": "198.51.100.8"}
        });
        let (wan, ip) = first_wan_ipv4(&device).unwrap();
        assert_eq!(wan, "wan2");
        assert_eq!(ip.to_string(), "203.0.113.5");
    }

    #[test]
    fn wan1_wins_over_later_wans() {
        let device = json!({
            "wan1": {"ip": "203.0.113.9"},
            "wan2": {"ip": "198.51.100.8"}
        });
        let (wan, ip) = first_wan_ipv4(&device).unwrap();
        assert_eq!(wan, "wan1");
        assert_eq!(ip.to_string(), "203.0.113.9");
    }

    #[test]
    fn unspecified_and_blank_addresses_are_skipped() {
        let device = json!({
            "wan1": {"ip": "0.0.0.0"},
            "wan2": {},
            "wan3": {"ip": "  "}
        });
        assert!(first_wan_ipv4(&device).is_none());
    }

    #[test]
    fn stat_device_without_gateway_feature_still_yields_wan2() {
        let body = json!({
            "data": [
                {"type": "udm", "wan1": {"ip": ""}, "wan2": {"ip": "203.0.113.7"}}
            ]
        });
        assert_eq!(wan_from_stat(&body).unwrap(), "203.0.113.7");
    }

    #[test]
    fn down_wan_is_skipped() {
        let device = json!({
            "wan1": {"ip": "198.51.100.9", "up": false},
            "wan2": {"ip": "203.0.113.5", "up": true}
        });
        let (wan, ip) = first_wan_ipv4(&device).unwrap();
        assert_eq!(wan, "wan2");
        assert_eq!(ip.to_string(), "203.0.113.5");
    }

    #[test]
    fn stat_device_skips_a_non_console_listed_first() {
        let body = json!({
            "data": [
                {"type": "usw", "wan1": {"ip": "198.51.100.9", "up": true}},
                {"type": "udm", "wan1": {"ip": "203.0.113.7", "up": true}}
            ]
        });
        assert_eq!(wan_from_stat(&body).unwrap(), "203.0.113.7");
    }

    #[test]
    fn stat_device_without_a_console_is_an_error() {
        let body = json!({
            "data": [
                {"type": "usw", "wan1": {"ip": "198.51.100.9", "up": true}}
            ]
        });
        assert!(wan_from_stat(&body).is_err());
    }

    #[test]
    fn redirect_is_visible_to_the_caller() {
        let raw =
            b"HTTP/1.1 302 Found\r\nLocation: https://203.0.113.9/\r\nContent-Length: 0\r\n\r\n";
        let (status, _) = parse_http_response(raw).unwrap();
        assert_eq!(status, 302);
    }

    #[test]
    fn chunked_json_body_is_decoded() {
        let raw =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1}\r\n0\r\n\r\n";
        let (status, body) = parse_http_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, "{\"a\":1}");
        assert_eq!(
            decode_chunked(b"5\r\nhello\r\n0\r\n\r\n").unwrap(),
            b"hello"
        );
    }

    #[test]
    fn content_length_response_is_complete_without_eof() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}trailing";
        assert!(http_message_complete(raw).unwrap());
        let (status, body) = parse_http_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, "{}");
        assert!(!http_message_complete(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{").unwrap());
    }

    #[test]
    fn huge_chunk_size_is_rejected() {
        let mut raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        raw.extend(format!("{:x}\r\n", usize::MAX).into_bytes());
        assert!(parse_http_response(&raw).is_err());
    }

    #[test]
    fn an_unconfigured_certificate_is_refused() {
        let Err(UnifiFailure::Rejected(message)) = enforce_pin(b"console-cert", None) else {
            panic!("missing pin must be rejected");
        };
        assert!(message.contains(&hex_sha256(b"console-cert")));
    }

    #[test]
    fn only_the_configured_certificate_is_accepted() {
        let fingerprint = hex_sha256(b"console-cert");
        assert!(enforce_pin(b"console-cert", Some(fingerprint.as_str())).is_ok());
        assert!(enforce_pin(b"other-cert", Some(fingerprint.as_str())).is_err());
    }

    #[test]
    fn public_ipv4_is_accepted() {
        assert_eq!(parse_public_ipv4("203.0.113.5").unwrap(), "203.0.113.5");
    }

    #[test]
    fn private_and_cgnat_addresses_are_rejected() {
        for address in [
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "100.64.0.1",
            "127.0.0.1",
            "0.0.0.0",
        ] {
            assert!(parse_public_ipv4(address).is_err(), "{address}");
        }
    }

    #[test]
    fn unreadable_public_ip_text_is_rejected() {
        assert!(parse_public_ipv4("not-an-ip").is_err());
        assert!(parse_public_ipv4("2001:db8::1").is_err());
    }
}

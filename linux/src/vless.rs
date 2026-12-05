use crate::data::{Settings, VlessKey};
use serde_json::json;
use std::collections::HashMap;

fn percent_decode(s: &str) -> String {
    crate::util::percent_decode(s)
}

fn split_host_port(s: &str) -> Option<(String, u16)> {
    let s = s.trim().trim_end_matches('/');
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse().ok())
            .unwrap_or(443u16);
        return Some((host.to_string(), port));
    }
    // Без скобок IPv6 не разбираем: двоеточий больше одного — это адрес без порта.
    if s.matches(':').count() != 1 {
        return Some((s.to_string(), 443));
    }
    let (host, port) = s.rsplit_once(':')?;
    if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
        return Some((s.to_string(), 443));
    }
    Some((host.to_string(), port.parse().ok()?))
}

pub fn parse(uri: &str) -> Result<VlessKey, ()> {
    let rest = uri.strip_prefix("vless://").ok_or(())?;
    let (uuid, rest) = rest.split_once('@').ok_or(())?;
    let (host_port, hash) = rest.split_once('#').unwrap_or((rest, ""));
    let name = if hash.is_empty() {
        "VLESS Server".to_string()
    } else {
        percent_decode(hash)
    };
    let (host_port, query) = host_port.split_once('?').unwrap_or((host_port, ""));

    let mut params = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        params.insert(k.to_string(), percent_decode(v));
    }

    let (host, port) = split_host_port(host_port).ok_or(())?;
    if host.is_empty() || uuid.is_empty() {
        return Err(());
    }

    Ok(VlessKey {
        uid: new_uid(),
        name,
        key_type: "vless".to_string(),
        host,
        port,
        raw: uri.to_string(),
        uuid: uuid.to_string(),
        params,
    })
}

fn new_uid() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    format!("{:x}{:x}", nanos, COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Текст подписки: либо список vless:// строк, либо base64 от него.
pub fn parse_subscription(text: &str) -> Vec<VlessKey> {
    let clean: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if let Some(decoded) = crate::util::base64_decode(&clean) {
        if let Ok(s) = String::from_utf8(decoded) {
            if s.contains("vless://") {
                return parse_tokens(&s);
            }
        }
    }
    parse_tokens(text)
}

fn parse_tokens(text: &str) -> Vec<VlessKey> {
    let mut keys = Vec::new();
    for token in text.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ',')
    }) {
        if token.starts_with("vless://") {
            if let Ok(key) = parse(token) {
                keys.push(key);
            }
        }
    }
    keys
}

fn param<'a>(params: &'a HashMap<String, String>, name: &str, fallback: &'a str) -> &'a str {
    params.get(name).map(String::as_str).unwrap_or(fallback)
}

pub fn build_config(key: &VlessKey, settings: &Settings) -> String {
    let mut sockopt = json!({ "tcpFastOpen": true, "tcpNoDelay": true });
    if settings.fragment_enabled {
        // Анти-DPI: дробим TLS ClientHello (не даём провайдеру спалить соединение).
        sockopt["fragment"] = json!({
            "packets": "tlshello",
            "length": "100-200",
            "interval": "10-20"
        });
    }

    let network = param(&key.params, "type", "tcp");
    let security = param(&key.params, "security", "none");
    let flow = param(&key.params, "flow", "");

    let mut stream = json!({ "network": network, "sockopt": sockopt });

    match security {
        "tls" => {
            let mut tls = json!({
                "serverName": param(&key.params, "sni", ""),
                "fingerprint": param(&key.params, "fp", ""),
            });
            if let Some(alpn) = key.params.get("alpn") {
                let list: Vec<&str> = alpn
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                if !list.is_empty() {
                    tls["alpn"] = json!(list);
                }
            }
            let insecure = key
                .params
                .get("allowInsecure")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            if insecure {
                tls["allowInsecure"] = json!(true);
            }
            stream["security"] = json!("tls");
            stream["tlsSettings"] = tls;
        }
        "reality" => {
            stream["security"] = json!("reality");
            stream["realitySettings"] = json!({
                "publicKey": param(&key.params, "pbk", ""),
                "shortId": param(&key.params, "sid", ""),
                "serverName": param(&key.params, "sni", ""),
                "fingerprint": param(&key.params, "fp", "chrome"),
            });
        }
        _ => {}
    }

    match network {
        "ws" => {
            let mut ws = json!({});
            let path = param(&key.params, "path", "");
            if !path.is_empty() {
                ws["path"] = json!(path);
            }
            let host = param(&key.params, "host", "");
            if !host.is_empty() {
                ws["headers"] = json!({ "Host": host });
            }
            stream["wsSettings"] = ws;
        }
        "grpc" => {
            let svc = param(&key.params, "serviceName", "");
            if !svc.is_empty() {
                stream["grpcSettings"] = json!({ "serviceName": svc });
            }
        }
        // Главная правка: раньше для xhttp не было *Settings вообще,
        // xray уходил на "/" вместо секретного path — сервер отвечал 404
        // и провайдер мог забанить IP. Теперь путь/хост/режим передаются.
        "xhttp" | "splithttp" => {
            let mut xh = json!({});
            let path = param(&key.params, "path", "/");
            xh["path"] = json!(if path.is_empty() { "/" } else { path });
            let host = param(&key.params, "host", "");
            if !host.is_empty() {
                xh["host"] = json!(host);
            }
            let mode = param(&key.params, "mode", "");
            if !mode.is_empty() {
                xh["mode"] = json!(mode);
            }
            let key_name = if network == "splithttp" {
                "splithttpSettings"
            } else {
                "xhttpSettings"
            };
            stream[key_name] = xh;
        }
        "httpupgrade" => {
            let mut hu = json!({});
            let path = param(&key.params, "path", "/");
            hu["path"] = json!(if path.is_empty() { "/" } else { path });
            let host = param(&key.params, "host", "");
            if !host.is_empty() {
                hu["host"] = json!(host);
            }
            stream["httpupgradeSettings"] = hu;
        }
        "tcp" if param(&key.params, "headerType", "") == "http" => {
            stream["tcpSettings"] = json!({
                "header": {
                    "type": "http",
                    "request": {
                        "path": [param(&key.params, "path", "/")],
                        "headers": { "Host": [param(&key.params, "host", key.host.as_str())] }
                    }
                }
            });
        }
        _ => {}
    }

    let mut user = json!({ "id": key.uuid, "encryption": "none" });
    if !flow.is_empty() {
        user["flow"] = json!(flow);
    }

    let outbound = json!({
        "tag": "proxy",
        "protocol": "vless",
        "settings": { "vnext": [{ "address": key.host, "port": key.port, "users": [user] }] },
        "streamSettings": stream
    });

    let inbounds = if settings.tun_mode {
        json!([{
            "tag": "tun-in",
            "protocol": "tun",
            "settings": {
                "name": "xray0",
                "mtu": 1500,
                "gateway": ["172.19.0.1/30", "fc00::1/64"],
                "dns": ["1.1.1.1", "8.8.8.8"],
                "autoSystemRoutingTable": ["0.0.0.0/0", "::/0"],
                "autoOutboundsInterface": "auto",
                // Блокируем DNS-утечки мимо туннеля.
                "autoSystemWfpBlockLeak": ["dns"]
            },
            "sniffing": { "enabled": true, "destOverride": ["http", "tls"] }
        }])
    } else {
        json!([
            {
                "tag": "socks-in",
                "port": settings.socks_port,
                "listen": "127.0.0.1",
                "protocol": "socks",
                "settings": { "udp": true },
                "sniffing": { "enabled": true, "destOverride": ["http", "tls"] }
            },
            {
                "tag": "http-in",
                "port": settings.http_port,
                "listen": "127.0.0.1",
                "protocol": "http",
                "settings": {},
                "sniffing": { "enabled": true, "destOverride": ["http", "tls"] }
            }
        ])
    };

    let mut rules = vec![json!({
        "type": "field",
        "ip": ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "127.0.0.0/8"],
        "outboundTag": "direct"
    })];
    if settings.dns_proxy && !settings.tun_mode {
        rules.push(json!({ "type": "field", "port": 53, "outboundTag": "proxy" }));
    }
    let split: Vec<String> = settings
        .split_domains
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| format!("domain:{l}"))
        .collect();
    if !split.is_empty() {
        rules.push(json!({ "type": "field", "domain": split, "outboundTag": "direct" }));
    }

    serde_json::to_string_pretty(&json!({
        "log": { "loglevel": "warning" },
        "inbounds": inbounds,
        "outbounds": [
            outbound,
            { "tag": "direct", "protocol": "freedom" },
            { "tag": "block", "protocol": "blackhole" }
        ],
        // AsIs: не резолвим домены локально -> нет DNS-утечек, сервер резолвит сам.
        "routing": { "domainStrategy": "AsIs", "rules": rules }
    }))
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_link() {
        let key = parse(
            "vless://98e191d7-60c7-459d-bd13-a071570772d5@46.227.155.5:9443?encryption=none&flow=xtls-rprx-vision&fp=chrome&pbk=KEY&security=reality&sid=SID&sni=probe.example.com&type=tcp#Test",
        )
        .unwrap();
        assert_eq!(key.host, "46.227.155.5");
        assert_eq!(key.port, 9443);
        assert_eq!(key.name, "Test");
        assert_eq!(key.params.get("sni").unwrap(), "probe.example.com");
    }

    #[test]
    fn decodes_percent_encoded_path() {
        let key = parse("vless://u@1.2.3.4:443?type=xhttp&path=%2Fsecret%2Fpath&mode=auto").unwrap();
        assert_eq!(key.params.get("path").unwrap(), "/secret/path");
        let cfg = build_config(&key, &Settings::default());
        assert!(cfg.contains("\"xhttpSettings\""));
        assert!(cfg.contains("/secret/path"));
    }
}

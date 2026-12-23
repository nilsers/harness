//! Modern-era (2026-07-28) request metadata: the `_meta` envelope, standard
//! HTTP headers (`Mcp-Method`, `Mcp-Name`, `Mcp-Param-*`), and `x-mcp-header`
//! parameter validation for tool schemas.

use serde_json::{json, Value};

use crate::stdio::CLIENT_INFO_NAME;
use harness_code::crypto::base64_encode;

pub(crate) const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";

pub(crate) const META_PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub(crate) const META_CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
pub(crate) const META_CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub(crate) const META_PROGRESS_TOKEN: &str = "io.modelcontextprotocol/progressToken";

pub(crate) const MODERN_UNSUPPORTED_VERSION: i64 = -32022;
pub(crate) const MODERN_HEADER_MISMATCH: i64 = -32020;

pub(crate) fn client_info() -> Value {
    json!({"name": CLIENT_INFO_NAME, "version": env!("CARGO_PKG_VERSION")})
}

pub(crate) fn modern_meta(version: &str) -> Value {
    json!({
        META_PROTOCOL_VERSION: version,
        META_CLIENT_CAPABILITIES: json!({"elicitation": {"form": {}, "url": {}}}),
        META_CLIENT_INFO: client_info(),
    })
}

pub(crate) fn modern_params(version: &str, extra: Value) -> Value {
    modern_params_for(version, extra, None)
}

pub(crate) fn modern_params_for(
    version: &str,
    extra: Value,
    progress_token: Option<String>,
) -> Value {
    let mut meta = modern_meta(version);
    if let Some(token) = progress_token {
        if let Value::Object(map) = &mut meta {
            map.insert(META_PROGRESS_TOKEN.to_string(), Value::String(token));
        }
    }
    match extra {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            out.insert("_meta".to_string(), meta);
            out.extend(map);
            Value::Object(out)
        }
        _ => json!({"_meta": meta}),
    }
}

pub(crate) fn header_value_is_plain(s: &str) -> bool {
    !s.is_empty()
        && s.as_bytes()
            .iter()
            .all(|b| matches!(b, 0x20 | 0x09 | 0x21..=0x7E))
        && !s.starts_with(' ')
        && !s.ends_with(' ')
}

pub(crate) fn encode_header_value(raw: &str) -> String {
    let sentinel = raw.starts_with("=?base64?") && raw.ends_with("?=");
    if !sentinel && header_value_is_plain(raw) {
        raw.to_string()
    } else {
        format!("=?base64?{}?=", base64_encode(raw.as_bytes()))
    }
}

pub(crate) fn mcp_method_header(method: &str) -> String {
    if header_value_is_plain(method) {
        method.to_string()
    } else {
        format!("=?base64?{}?=", base64_encode(method.as_bytes()))
    }
}

pub(crate) fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

pub(crate) fn validate_mcp_param_name(name: &str) -> std::result::Result<(), String> {
    if name.is_empty() {
        return Err("empty name".to_string());
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err("name contains characters outside [A-Za-z0-9_.-]".to_string());
    }
    Ok(())
}

fn collect_reachable_property_nodes<'a>(
    schema: &'a Value,
    path: &str,
    out: &mut Vec<(String, &'a Value)>,
) {
    if let Some(props) = schema.get("properties").and_then(Value::as_object) {
        for (key, value) in props {
            let next = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            out.push((next.clone(), value));
            collect_reachable_property_nodes(value, &next, out);
        }
    }
}

pub(crate) fn validate_x_mcp_headers(
    input_schema: &Value,
) -> std::result::Result<Vec<(String, String)>, String> {
    let mut nodes = Vec::new();
    collect_reachable_property_nodes(input_schema, "", &mut nodes);

    let mut headers = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (path, node) in nodes {
        let Some(header) = node.get("x-mcp-header").and_then(Value::as_str) else {
            continue;
        };
        if header.is_empty() || !header.bytes().all(is_tchar) {
            return Err(format!(
                "x-mcp-header value '{header}' is empty or contains invalid characters"
            ));
        }
        let type_name = node.get("type").and_then(Value::as_str).unwrap_or("object");
        if type_name != "string" && type_name != "integer" && type_name != "boolean" {
            return Err(format!(
                "x-mcp-header '{header}' applies to property '{path}' of type '{type_name}'; only string, integer, and boolean are supported"
            ));
        }
        if !seen.insert(header.to_ascii_lowercase()) {
            return Err(format!(
                "x-mcp-header '{header}' is used by more than one property"
            ));
        }
        validate_mcp_param_name(header)?;
        headers.push((header.to_string(), path));
    }
    Ok(headers)
}

fn primitive_header_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub(crate) fn header_values_for_tool(
    tool_name: &str,
    args: &Value,
    schema: &Value,
) -> Vec<(String, String)> {
    let Ok(param_headers) = validate_x_mcp_headers(schema) else {
        return Vec::new();
    };
    let mut out = vec![("Mcp-Name".to_string(), encode_header_value(tool_name))];
    for (header, path) in param_headers {
        let Some(raw) = path
            .split('.')
            .try_fold(args, |acc, key| acc.get(key))
            .and_then(primitive_header_text)
        else {
            continue;
        };
        out.push((format!("Mcp-Param-{header}"), encode_header_value(&raw)));
    }
    out
}

pub(crate) fn parse_supported_versions(data: &Value) -> Vec<String> {
    data.get("supported")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

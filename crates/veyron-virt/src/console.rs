use veyron_core::error::Result;
use veyron_core::vm::console::{missing_console, ConsoleEndpoint, ConsoleProtocol};

/// Parse SPICE or VNC console details from live libvirt domain XML.
///
/// Passwords and other secrets are ignored and never copied into the endpoint.
pub fn parse_console_endpoint(xml: &str) -> Result<ConsoleEndpoint> {
    let graphics = graphics_blocks(xml);
    if let Some(block) = graphics
        .iter()
        .find(|block| attr_of(block, "type").as_deref() == Some("spice"))
    {
        return Ok(parse_graphics(block, ConsoleProtocol::Spice));
    }
    if let Some(block) = graphics
        .iter()
        .find(|block| attr_of(block, "type").as_deref() == Some("vnc"))
    {
        return Ok(parse_graphics(block, ConsoleProtocol::Vnc));
    }
    Err(missing_console())
}

fn parse_graphics(block: &str, protocol: ConsoleProtocol) -> ConsoleEndpoint {
    let listen = first_element(block, "listen");
    let socket = attr_of(block, "socket")
        .or_else(|| {
            listen.as_ref().and_then(|listen| {
                if attr_of(listen, "type").as_deref() == Some("socket") {
                    attr_of(listen, "socket")
                } else {
                    None
                }
            })
        })
        .filter(|value| !value.is_empty());
    let host = listen
        .as_ref()
        .and_then(|listen| attr_of(listen, "address"))
        .or_else(|| attr_of(block, "listen"))
        .filter(|value| !value.is_empty());
    ConsoleEndpoint {
        protocol,
        host,
        port: parse_port(attr_of(block, "port").as_deref()),
        tls_port: parse_port(
            attr_of(block, "tlsPort")
                .or_else(|| attr_of(block, "tlsport"))
                .as_deref(),
        ),
        socket,
        password_protected: attr_of(block, "passwd").is_some_and(|value| !value.is_empty()),
    }
}

fn parse_port(value: Option<&str>) -> Option<u16> {
    let value = value?.trim();
    if value.is_empty() || value == "-1" {
        return None;
    }
    value.parse().ok().filter(|port| *port > 0)
}

fn graphics_blocks(xml: &str) -> Vec<&str> {
    elements(xml, "graphics")
}

fn first_element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    elements(xml, tag).into_iter().next()
}

fn elements<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut found = Vec::new();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut rest = xml;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        let next = after.chars().next().unwrap_or('\0');
        if !(next == '>' || next == '/' || next.is_ascii_whitespace()) {
            rest = &rest[start + 1..];
            continue;
        }
        let from_tag = &rest[start..];
        if let Some(self_end) = from_tag.find("/>") {
            if from_tag.find('>').is_some_and(|gt| self_end < gt) {
                found.push(&from_tag[..=self_end + 1]);
                rest = &from_tag[self_end + 2..];
                continue;
            }
        }
        if let Some(end) = from_tag.find(&close) {
            found.push(&from_tag[..end + close.len()]);
            rest = &from_tag[end + close.len()..];
        } else {
            break;
        }
    }
    found
}

fn attr_of(block: &str, attr: &str) -> Option<String> {
    let open_end = block.find('>')?;
    let open = &block[..open_end];
    for quote in ['"', '\''] {
        let key = format!("{attr}={quote}");
        if let Some(start) = find_attr(open, &key) {
            let rest = &open[start + key.len()..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

fn find_attr(open: &str, key: &str) -> Option<usize> {
    let mut search = open;
    let mut offset = 0;
    while let Some(index) = search.find(key) {
        let absolute = offset + index;
        let boundary = absolute == 0
            || open.as_bytes()[absolute - 1].is_ascii_whitespace()
            || open.as_bytes()[absolute - 1] == b'<';
        if boundary {
            return Some(absolute);
        }
        offset = absolute + 1;
        search = &open[offset..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use veyron_core::error::Error;

    #[test]
    fn spice_endpoint_reads_host_port_and_tls() {
        let xml = r#"
            <domain>
              <devices>
                <graphics type='spice' port='5900' tlsPort='5901' listen='127.0.0.1' passwd='secret'>
                  <listen type='address' address='127.0.0.1'/>
                </graphics>
              </devices>
            </domain>
        "#;
        let endpoint = parse_console_endpoint(xml).unwrap();
        assert_eq!(endpoint.protocol, ConsoleProtocol::Spice);
        assert_eq!(endpoint.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(endpoint.port, Some(5900));
        assert_eq!(endpoint.tls_port, Some(5901));
        assert!(endpoint.password_protected);
        let rendered = format!("{endpoint:?} {}", endpoint.display_target());
        assert!(!rendered.contains("secret"));
        assert_eq!(
            endpoint.connection_uri().unwrap(),
            "spice://127.0.0.1?port=5900&tls-port=5901"
        );
    }

    #[test]
    fn spice_unix_socket_is_discovered() {
        let xml = "<graphics type='spice' socket='/run/user/1000/spice.sock'/>";
        let endpoint = parse_console_endpoint(xml).unwrap();
        assert_eq!(
            endpoint.socket.as_deref(),
            Some("/run/user/1000/spice.sock")
        );
        assert_eq!(
            endpoint.connection_uri().unwrap(),
            "spice+unix:///run/user/1000/spice.sock"
        );
    }

    #[test]
    fn vnc_endpoint_reads_autoport_assignment() {
        let xml = r#"
            <graphics type='vnc' port='5904' autoport='yes'>
              <listen type='address' address='127.0.0.1'/>
            </graphics>
        "#;
        let endpoint = parse_console_endpoint(xml).unwrap();
        assert_eq!(endpoint.protocol, ConsoleProtocol::Vnc);
        assert_eq!(endpoint.port, Some(5904));
        assert_eq!(endpoint.connection_uri().unwrap(), "vnc://127.0.0.1:5904");
    }

    #[test]
    fn spice_is_preferred_when_both_consoles_exist() {
        let xml = r#"
            <graphics type='vnc' port='5901'/>
            <graphics type='spice' port='5900'/>
        "#;
        let endpoint = parse_console_endpoint(xml).unwrap();
        assert_eq!(endpoint.protocol, ConsoleProtocol::Spice);
    }

    #[test]
    fn missing_graphical_console_is_reported() {
        let error =
            parse_console_endpoint("<devices><video><model type='virtio'/></video></devices>")
                .unwrap_err();
        assert!(matches!(error, Error::ConsoleUnavailable(_)));
        assert!(error.to_string().contains("no SPICE or VNC"));
    }

    #[test]
    fn unassigned_port_is_treated_as_missing() {
        let endpoint = parse_console_endpoint("<graphics type='spice' port='-1'/>").unwrap();
        assert!(endpoint.port.is_none());
        assert!(matches!(
            endpoint.connection_uri(),
            Err(Error::ConsoleUnavailable(_))
        ));
    }
}

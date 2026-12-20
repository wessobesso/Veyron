use std::fmt;

/// Opaque identifier for a virtual machine definition.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VmId(String);

impl VmId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for VmId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// PCI address of a host device, stored as domain:bus:slot.function.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PciAddress {
    pub domain: u16,
    pub bus: u8,
    pub slot: u8,
    pub function: u8,
}

impl PciAddress {
    pub fn new(domain: u16, bus: u8, slot: u8, function: u8) -> Self {
        Self {
            domain,
            bus,
            slot,
            function,
        }
    }

    pub fn parse(value: &str) -> crate::error::Result<Self> {
        let value = value.trim();
        let (rest, function) = value.rsplit_once('.').ok_or_else(|| {
            crate::error::Error::InvalidConfig(format!("invalid PCI address: {value}"))
        })?;
        let mut parts = rest.split(':');
        let domain = parts.next().unwrap_or_default();
        let bus = parts.next().unwrap_or_default();
        let slot = parts.next().unwrap_or_default();
        if parts.next().is_some() || domain.is_empty() || bus.is_empty() || slot.is_empty() {
            return Err(crate::error::Error::InvalidConfig(format!(
                "invalid PCI address: {value}"
            )));
        }
        Ok(Self::new(
            parse_hex_u16(domain, value)?,
            parse_hex_u8(bus, value)?,
            parse_hex_u8(slot, value)?,
            parse_hex_u8(function, value)?,
        ))
    }
}

fn parse_hex_u16(part: &str, original: &str) -> crate::error::Result<u16> {
    u16::from_str_radix(part.trim_start_matches("0x"), 16)
        .map_err(|_| crate::error::Error::InvalidConfig(format!("invalid PCI address: {original}")))
}

fn parse_hex_u8(part: &str, original: &str) -> crate::error::Result<u8> {
    u8::from_str_radix(part.trim_start_matches("0x"), 16)
        .map_err(|_| crate::error::Error::InvalidConfig(format!("invalid PCI address: {original}")))
}

impl fmt::Display for PciAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04x}:{:02x}:{:02x}.{}",
            self.domain, self.bus, self.slot, self.function
        )
    }
}

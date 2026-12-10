// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) Qualcomm Technologies, Inc. and/or its subsidiaries.

use indexmap::IndexMap;

use anyhow::{Context, bail};
use owo_colors::OwoColorize;
use std::str::FromStr;

use crate::{
    FirehoseResetMode, FirehoseStatus, QdlChan, firehose_configure, firehose_read, firehose_reset,
    types::FirehoseStorageInfo,
};

/// The highest protocol version currently supported by the library
const FH_PROTO_VERSION_SUPPORTED: u32 = 1;

// Parsers are kept separate for more flexibility (e.g. log replay analysis)

/// Fetch an attribute and parse it, attaching context on a missing key or a
/// value that fails to parse.
fn parse_attr<T>(attrs: &IndexMap<String, String>, key: &str) -> anyhow::Result<T>
where
    T: FromStr,
    T::Err: std::error::Error + Send + Sync + 'static,
{
    let val = attrs
        .get(key)
        .with_context(|| format!("Device response is missing the '{key}' attribute"))?;
    val.parse::<T>()
        .with_context(|| format!("Couldn't parse '{key}' attribute value \"{val}\""))
}

/// Check "value" for ack/nak (generic)
pub fn firehose_parser_ack_nak<T: QdlChan>(
    _: &mut T,
    attrs: &IndexMap<String, String>,
) -> Result<FirehoseStatus, anyhow::Error> {
    let val = attrs.get("value");
    match val.map(|s| s.as_str()) {
        Some("ACK") => Ok(FirehoseStatus::Ack),
        Some("NAK") => Ok(FirehoseStatus::Nak),
        _ => bail!("Got malformed data: {:?}", attrs),
    }
}

/// Parse the \<configure\> response
pub fn firehose_parser_configure_response<T: QdlChan>(
    channel: &mut T,
    attrs: &IndexMap<String, String>,
) -> Result<FirehoseStatus, anyhow::Error> {
    if let Ok(status) = firehose_parser_ack_nak(channel, attrs) {
        // The device can't handle that big of a buffer and it auto-reconfigures to the max it can
        if status == FirehoseStatus::Nak {
            if attrs.contains_key("MaxPayloadSizeToTargetInBytes") {
                channel.mut_fh_config().send_buffer_size =
                    parse_attr(attrs, "MaxPayloadSizeToTargetInBytes")?;
            } else {
                firehose_reset(channel, &FirehoseResetMode::ResetToEdl, 0)?;
                bail!("firehose <configure> failed, try again with  --verbose-firehose")
            }
        }
    }

    let device_max_write_payload_size: usize =
        parse_attr(attrs, "MaxPayloadSizeToTargetInBytesSupported")?;

    // TODO: define version of the spec we support and validate it
    let version = attrs
        .get("Version")
        .context("Device response is missing the 'Version' attribute")?;
    let min_version_supported: u32 = parse_attr(attrs, "MinVersionSupported")?;

    println!("Found protocol version {}", version.bright_blue());

    if min_version_supported > FH_PROTO_VERSION_SUPPORTED {
        bail!(
            "Device requires protocol version >= {}, the library only supports up to v{}",
            min_version_supported.bright_red(),
            FH_PROTO_VERSION_SUPPORTED.bright_blue()
        );
    }

    // TODO: MaxPayloadSizeFromTargetInBytes seems useless when xfers are abstracted through libusb
    // TODO: ^ is usually 1kiB (reaaally small), newer (citation needed) devices don't advertise it

    channel.mut_fh_config().xml_buf_size = parse_attr(attrs, "MaxXMLSizeInBytes")?;
    channel.mut_fh_config().send_buffer_size = parse_attr(attrs, "MaxPayloadSizeToTargetInBytes")?;

    // If the device can take a larger buffer, reconfigure it.
    if channel.fh_config().send_buffer_size < device_max_write_payload_size {
        println!(
            "Reconfiguring the device to use a larger ({}kB) send buffer",
            device_max_write_payload_size / 1024
        );

        channel.mut_fh_config().send_buffer_size = device_max_write_payload_size;
        firehose_configure(channel, true)?;
        firehose_read(channel, firehose_parser_ack_nak)?;
    }

    Ok(FirehoseStatus::Ack)
}

/// Pick the storage geometry out of a \<getstorageinfo\> log message
///
/// The device reports it as a JSON object embedded in a log message, e.g.
/// `INFO: {"storage_info": {"total_blocks":61071360, "block_size":512, ...}}`.
/// Returns None for any other log message.
pub fn firehose_parser_storage_info(log: &str) -> Option<FirehoseStorageInfo> {
    #[derive(serde::Deserialize)]
    struct Report {
        storage_info: FirehoseStorageInfo,
    }

    let json = &log[log.find('{')?..];
    // Take the first JSON value only, in case anything follows it
    let report = serde_json::Deserializer::from_str(json)
        .into_iter::<Report>()
        .next()?
        .ok()?;
    Some(report.storage_info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_info_emmc() {
        // As reported by an Arduino UNO Q, serial number zeroed
        let info = firehose_parser_storage_info(
            r#"INFO: {"storage_info": {"total_blocks":61071360, "block_size":512, "page_size":512, "num_physical":4, "manufacturer_id":21, "serial_num":0, "fw_version":"1","mem_type":"eMMC","prod_name":"BUTC42"}}"#,
        )
        .unwrap();
        assert_eq!(info.total_blocks, 61071360);
        assert_eq!(info.block_size, 512);
        assert_eq!(info.size(), 31268536320);
        assert_eq!(info.num_physical, Some(4));
        assert_eq!(info.mem_type.as_deref(), Some("eMMC"));
        assert_eq!(info.prod_name.as_deref(), Some("BUTC42"));
    }

    #[test]
    fn storage_info_ufs() {
        // As reported for LUN0 of an RB3 Gen 2, serial number zeroed
        let info = firehose_parser_storage_info(
            r#"INFO: {"storage_info": {"total_blocks":30431232, "block_size":4096, "page_size":4096, "num_physical":6, "manufacturer_id":462, "serial_num":0, "fw_version":"700","mem_type":"UFS","prod_name":"KM2L9001CM-B518"}}"#,
        )
        .unwrap();
        assert_eq!(info.total_blocks, 30431232);
        assert_eq!(info.block_size, 4096);
        assert_eq!(info.size(), 124646326272);
        assert_eq!(info.num_physical, Some(6));
        assert_eq!(info.mem_type.as_deref(), Some("UFS"));
        assert_eq!(info.prod_name.as_deref(), Some("KM2L9001CM-B518"));
    }

    #[test]
    fn storage_info_only_geometry() {
        let info = firehose_parser_storage_info(
            r#"INFO: {"storage_info": {"total_blocks":2048, "block_size":4096}} trailing"#,
        )
        .unwrap();
        assert_eq!(info.size(), 2048 * 4096);
        assert_eq!(info.num_physical, None);
    }

    #[test]
    fn storage_info_other_logs() {
        assert_eq!(
            firehose_parser_storage_info("INFO: Binary build date"),
            None
        );
        assert_eq!(firehose_parser_storage_info(r#"INFO: {"other": 1}"#), None);
        assert_eq!(
            firehose_parser_storage_info(r#"INFO: {"storage_info": {"block_size":512}}"#),
            None
        );
        assert_eq!(firehose_parser_storage_info("INFO: {broken"), None);
    }
}

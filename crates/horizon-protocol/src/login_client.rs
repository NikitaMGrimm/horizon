//! The client's half of the 26.4 login options (`ClientHandshakePacketListenerImpl`). The game's
//! client and the proxy, which is its backend's client, both run it.
use crate::{
    Result,
    connection::Connection,
    crypto::{OPTION_COMPRESSION, OPTION_ENCRYPTION, SessionKeys, Side},
};

/// `ClientHandshakePacketListenerImpl.applyConnectionOptions`: each option applies
/// inbound, then `response` goes out, then it applies outbound. Both `ApplyOptions`
/// and `LoginFinished` use it.
pub fn apply_connection_options(
    c: &mut Connection,
    options: u8,
    pending_compression: Option<i32>,
    pending_keys: Option<&SessionKeys>,
    response: &[u8],
) -> Result<()> {
    let compression = if options & OPTION_COMPRESSION != 0 {
        Some(
            pending_compression
                .ok_or_else(|| crate::Error::new("compression was enabled without a threshold"))?,
        )
    } else {
        None
    };
    let encryption =
        if options & OPTION_ENCRYPTION != 0 {
            Some(pending_keys.ok_or_else(|| {
                crate::Error::new("encryption was enabled before the key exchange")
            })?)
        } else {
            None
        };
    if let Some(threshold) = compression {
        c.set_compression_inbound(threshold);
    }
    if let Some(keys) = encryption {
        let (inbound, _) = keys.stream_keys(Side::B);
        let (server_to_client, _) = keys.iv_pair();
        c.enable_inbound_encryption(&inbound, &server_to_client);
    }
    c.send(response)?;
    if let Some(threshold) = compression {
        c.set_compression_outbound(threshold);
    }
    if let Some(keys) = encryption {
        let (_, outbound) = keys.stream_keys(Side::B);
        let (_, client_to_server) = keys.iv_pair();
        c.enable_outbound_encryption(&outbound, &client_to_server);
    }
    Ok(())
}

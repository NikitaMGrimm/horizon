//! The server's half of the 26.4 login (docs: `ServerLoginPacketListenerImpl` and
//! `SessionKeyExchange`): the key packet, the client's key and signature, then
//! the connection options. The LAN host and the proxy both run this one code.
use crate::{
    Result,
    connection::Connection,
    crypto::{
        KeyExchange, OPTION_COMPRESSION, OPTION_ENCRYPTION, SessionKeys, Side, public_key_from_der,
        verify_client_key,
    },
    packets::login,
};

/// What the server keeps after the client's key packet: the session keys and
/// the integrity digest both sides derive from the exchange.
pub struct ServerSession {
    pub keys: SessionKeys,
    pub integrity: [u8; 32],
}

/// `ServerLoginPacketListenerImpl`: send `ClientboundKeyPacket`, read the
/// client's `ServerboundKeyPacket`, agree on the shared secret and verify the
/// client's signature. `hasJoinedServer` runs between this and
/// [`apply_encryption`], so a refused login goes out unencrypted.
pub fn key_exchange(
    c: &mut Connection,
    exchange: &KeyExchange,
    server_der: &[u8],
    name: &str,
) -> Result<ServerSession> {
    let mut salt_bytes = [0u8; 8];
    crate::crypto::random_bytes(&mut salt_bytes)?;
    let salt = i64::from_be_bytes(salt_bytes);
    c.send(
        &login::Clientbound::Key(login::Key {
            salt,
            server_id: "server".into(),
            public_key: server_der.to_vec(),
            should_authenticate: true,
        })
        .encode(),
    )?;
    let (id, payload) = c.recv()?;
    let (client_key_der, signature) = match login::Serverbound::decode(id, &payload)? {
        login::Serverbound::Key(k) => (k.client_key, k.signature),
        _ => return Err(crate::Error::new("unexpected packet during login")),
    };
    let client_key = public_key_from_der(&client_key_der)?;
    let shared = exchange.agree(&client_key)?;
    let (keys, integrity) = verify_client_key(
        &shared,
        salt,
        "server",
        server_der,
        name,
        &client_key_der,
        signature,
    )
    .map_err(|e| crate::Error::new(e))?;
    Ok(ServerSession { keys, integrity })
}

/// `ServerLoginPacketListenerImpl`: send `ApplyOptions(ENCRYPTION)`, read the
/// client's `OptionsApplied`, then switch encryption on.
pub fn apply_encryption(c: &mut Connection, session: &ServerSession) -> Result<()> {
    c.send(
        &login::Clientbound::ApplyOptions(login::ApplyOptions {
            options: OPTION_ENCRYPTION,
        })
        .encode(),
    )?;
    let (id, payload) = c.recv()?;
    match login::Serverbound::decode(id, &payload)? {
        login::Serverbound::OptionsApplied(_) => {}
        _ => return Err(crate::Error::new("unexpected packet during login")),
    }
    let (inbound, outbound) = session.keys.stream_keys(Side::A);
    let (server_to_client, client_to_server) = session.keys.iv_pair(&session.integrity);
    c.enable_encryption_keys(
        (&inbound, &client_to_server),
        (&outbound, &server_to_client),
    );
    Ok(())
}

/// The compression threshold an options mask names, or why it names none.
pub fn compression_threshold(options: u8, threshold: Option<i32>) -> Result<Option<i32>> {
    if options & OPTION_COMPRESSION == 0 {
        return Ok(None);
    }
    threshold
        .map(Some)
        .ok_or_else(|| crate::Error::new("compression was enabled without a threshold"))
}

/// `ClientHandshakePacketListenerImpl.applyConnectionOptions`: each option applies
/// inbound, then `response` goes out, then it applies outbound. Both `ApplyOptions`
/// and `LoginFinished` use it.
pub fn apply_connection_options(
    c: &mut Connection,
    options: u8,
    pending_compression: Option<i32>,
    pending_keys: Option<(&SessionKeys, &[u8; 32])>,
    side: Side,
    response: &[u8],
) -> Result<()> {
    let compression = compression_threshold(options, pending_compression)?;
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
    if let Some((keys, digest)) = encryption {
        let (inbound, _) = keys.stream_keys(side);
        let (server_to_client, _) = keys.iv_pair(digest);
        c.enable_inbound_encryption(&inbound, &server_to_client);
    }
    c.send(response)?;
    if let Some(threshold) = compression {
        c.set_compression_outbound(threshold);
    }
    if let Some((keys, digest)) = encryption {
        let (_, outbound) = keys.stream_keys(side);
        let (_, client_to_server) = keys.iv_pair(digest);
        c.enable_outbound_encryption(&outbound, &client_to_server);
    }
    Ok(())
}

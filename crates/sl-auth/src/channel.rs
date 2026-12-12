//! `EncryptedChannelManager`: messages for Remote Admin, the game console and admin chat,
//! sent inside `EncryptedMessageOutside`. A message is `channel (u8) | counter (u32 BE) | content`;
//! with a key it travels AES-GCM encrypted, and replays (counter not increasing) are dropped.

use sl_crypto::aes;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Channel {
    RemoteAdmin = 0,
    GameConsole = 1,
    AdminChat = 2,
}

impl Channel {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b {
            0 => Some(Self::RemoteAdmin),
            1 => Some(Self::GameConsole),
            2 => Some(Self::AdminChat),
            _ => None,
        }
    }

    /// `RequiredSecurityLevels`: only the game console may go unencrypted.
    pub fn requires_encryption(self) -> bool {
        self != Channel::GameConsole
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SecurityLevel {
    Unsecured = 0,
    EncryptedAndAuthenticated = 1,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChannelError {
    #[error("encryption key is not available")]
    NoKey,
    #[error("message on {0:?} was sent without encryption")]
    Unencrypted(Channel),
    #[error("malformed message")]
    Malformed,
    #[error("failed to decrypt")]
    Decrypt,
    #[error("replayed message (counter {got} <= {last})")]
    Replay { got: u32, last: u32 },
    #[error("encrypted channel counter exhausted; reconnect to establish a new channel")]
    Exhausted,
}

/// One side of a player's encrypted channel.
#[derive(Default)]
pub struct EncryptedChannel {
    key: Option<[u8; 32]>,
    tx_counter: u32,
    rx_counter: u32,
}

impl std::fmt::Debug for EncryptedChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncryptedChannel")
            .field("has_key", &self.key.is_some())
            .field("tx_counter", &self.tx_counter)
            .field("rx_counter", &self.rx_counter)
            .finish()
    }
}

impl EncryptedChannel {
    pub fn set_key(&mut self, key: [u8; 32]) {
        if self.key.is_none() {
            self.key = Some(key);
        }
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    pub fn exhausted(&self) -> bool {
        self.has_key() && (self.tx_counter == u32::MAX || self.rx_counter == u32::MAX)
    }

    /// The AES key, for the `enkey` debug command (`enable_crypto_debug` gates it).
    pub fn key(&self) -> Option<[u8; 32]> {
        self.key
    }

    /// `TryPack`: encrypts when a key is available.
    pub fn pack(
        &mut self,
        channel: Channel,
        content: &[u8],
    ) -> Result<(SecurityLevel, Vec<u8>), ChannelError> {
        if channel.requires_encryption() && self.key.is_none() {
            return Err(ChannelError::NoKey);
        }
        if self.exhausted() {
            return Err(ChannelError::Exhausted);
        }
        if self.tx_counter == u32::MAX {
            self.tx_counter = 0;
        }
        self.tx_counter += 1;
        let mut message = Vec::with_capacity(5 + content.len());
        message.push(channel as u8);
        message.extend_from_slice(&self.tx_counter.to_be_bytes());
        message.extend_from_slice(content);
        Ok(match &self.key {
            Some(key) => (
                SecurityLevel::EncryptedAndAuthenticated,
                aes::encrypt(&message, key),
            ),
            None => (SecurityLevel::Unsecured, message),
        })
    }

    /// `TryUnpack`. The counter check only applies to encrypted messages, as in the game.
    pub fn unpack(
        &mut self,
        level: SecurityLevel,
        data: &[u8],
    ) -> Result<(Channel, Vec<u8>), ChannelError> {
        let encrypted = level == SecurityLevel::EncryptedAndAuthenticated;
        let plain = if encrypted {
            let key = self.key.as_ref().ok_or(ChannelError::NoKey)?;
            aes::decrypt(data, key).map_err(|_| ChannelError::Decrypt)?
        } else {
            data.to_vec()
        };
        if plain.len() < 5 {
            return Err(ChannelError::Malformed);
        }
        let channel = Channel::from_byte(plain[0]).ok_or(ChannelError::Malformed)?;
        let counter = u32::from_be_bytes(plain[1..5].try_into().unwrap());
        if !encrypted {
            if channel.requires_encryption() {
                return Err(ChannelError::Unencrypted(channel));
            }
            return Ok((channel, plain[5..].to_vec()));
        }
        if self.exhausted() {
            return Err(ChannelError::Exhausted);
        }
        if counter <= self.rx_counter {
            return Err(ChannelError::Replay {
                got: counter,
                last: self.rx_counter,
            });
        }
        self.rx_counter = counter;
        Ok((channel, plain[5..].to_vec()))
    }
}

/// `EncryptedMessageOutside`'s payload (`SerializeEncryptedMessageOutside`): the security level,
/// then the data as a Mirror byte array.
pub fn encode_outside(level: SecurityLevel, data: &[u8]) -> Vec<u8> {
    let mut w = mirror_proto::NetworkWriter::new();
    w.write_u8(level as u8)
        .write_array_len(Some(data.len()))
        .write_bytes(data);
    w.into_bytes()
}

/// `DeserializeEncryptedMessageOutside`. Unknown levels are kept as unsecured by the cast in the
/// game, which then fails to unpack; here they are rejected outright.
pub fn decode_outside(payload: &[u8]) -> Option<(SecurityLevel, Vec<u8>)> {
    let mut r = mirror_proto::NetworkReader::new(payload);
    let level = match r.read_u8().ok()? {
        0 => SecurityLevel::Unsecured,
        1 => SecurityLevel::EncryptedAndAuthenticated,
        _ => return None,
    };
    let data = r
        .read_array_len()
        .ok()?
        .map_or(Some(&[][..]), |n| r.read_bytes(n).ok())?;
    Some((level, data.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_encrypted_counter_requires_a_fresh_channel() {
        let mut sender = EncryptedChannel::default();
        let mut receiver = EncryptedChannel::default();
        sender.set_key([7; 32]);
        receiver.set_key([7; 32]);
        sender.tx_counter = u32::MAX - 1;
        receiver.rx_counter = u32::MAX - 1;
        let (level, final_packet) = sender.pack(Channel::RemoteAdmin, b"last").unwrap();
        assert_eq!(receiver.unpack(level, &final_packet).unwrap().1, b"last");
        assert!(receiver.exhausted());
        assert_eq!(
            sender.pack(Channel::RemoteAdmin, b"next"),
            Err(ChannelError::Exhausted)
        );
    }

    #[test]
    fn debug_does_not_expose_the_channel_key() {
        let mut channel = EncryptedChannel::default();
        channel.set_key([42; 32]);
        let debug = format!("{channel:?}");
        assert!(debug.contains("has_key: true"));
        assert!(!debug.contains("42"));
    }

    #[test]
    fn encrypted_round_trip_and_replay() {
        let (mut server, mut client) = (EncryptedChannel::default(), EncryptedChannel::default());
        assert_eq!(
            server.pack(Channel::RemoteAdmin, b"x"),
            Err(ChannelError::NoKey)
        );
        server.set_key([3; 32]);
        client.set_key([3; 32]);
        let (level, data) = server.pack(Channel::RemoteAdmin, b"players").unwrap();
        assert_eq!(level, SecurityLevel::EncryptedAndAuthenticated);
        assert_eq!(
            client.unpack(level, &data).unwrap(),
            (Channel::RemoteAdmin, b"players".to_vec())
        );
        assert!(matches!(
            client.unpack(level, &data),
            Err(ChannelError::Replay { .. })
        ));
    }

    #[test]
    fn invalid_ciphertext_does_not_advance_the_receive_counter() {
        let (mut sender, mut receiver) = (EncryptedChannel::default(), EncryptedChannel::default());
        sender.set_key([7; 32]);
        receiver.set_key([7; 32]);
        let (level, packet) = sender.pack(Channel::RemoteAdmin, b"command").unwrap();
        let mut tampered = packet.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(
            receiver.unpack(level, &tampered),
            Err(ChannelError::Decrypt)
        );
        assert_eq!(receiver.unpack(level, &packet).unwrap().1, b"command");
        assert!(matches!(
            receiver.unpack(level, &packet),
            Err(ChannelError::Replay { .. })
        ));
    }

    #[test]
    fn unencrypted_only_for_the_console() {
        let mut c = EncryptedChannel::default();
        let (level, data) = c.pack(Channel::GameConsole, b"hi").unwrap();
        assert_eq!(level, SecurityLevel::Unsecured);
        assert_eq!(
            c.unpack(level, &data).unwrap(),
            (Channel::GameConsole, b"hi".to_vec())
        );
        let mut forged = data.clone();
        forged[0] = Channel::RemoteAdmin as u8;
        assert_eq!(
            c.unpack(SecurityLevel::Unsecured, &forged),
            Err(ChannelError::Unencrypted(Channel::RemoteAdmin))
        );
    }
}

//! Tamper-evident plugin state: a plugin's [`StateEnvelope`] sealed in a Morrow `MRSE` v1
//! envelope (HMAC-SHA256, `morrow::seal_checkpoint`).
//!
//! The sealed payload is the envelope's canonical JSON (`{"version":..,"json":..}`) and the
//! envelope binds it to the plugin by its workflow id (`zeile.plugin-state/<plugin>`), so
//! state sealed for one plugin never opens as another's. Opening verifies the tag in
//! constant time (`morrow::open_sealed_checkpoint`) before anything is decoded.
//!
//! Keys are caller-supplied: Zeile never hardcodes one and never logs one. A [`SealKey`]
//! holds 32 secret bytes and a public key id for rotation; its `Debug` output redacts the
//! bytes, and no error message ever contains them. Use [`inspect_sealed_state`] to read
//! the (unauthenticated) key id before choosing which key to open with.

use std::fmt;

use morrow::{
    SEALED_FORMAT_VERSION, SealError, SealMeta, inspect_sealed_checkpoint, is_sealed_checkpoint,
    open_sealed_checkpoint, seal_checkpoint,
};
use serde::{Deserialize, Serialize};
use zeile_protocol::StateEnvelope;

/// Length in bytes of a [`SealKey`].
pub const SEAL_KEY_LEN: usize = 32;

/// Prefix of the `MRSE` workflow id that binds sealed state to one plugin.
pub const SEALED_STATE_WORKFLOW_PREFIX: &str = "zeile.plugin-state/";

/// Longest key id, in bytes.
pub const MAX_SEAL_KEY_ID_BYTES: usize = 128;

/// A 32-byte HMAC-SHA256 key and its public id. The bytes are never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct SealKey {
    id: String,
    bytes: [u8; SEAL_KEY_LEN],
}

impl SealKey {
    /// A key named `id` (non-empty, at most [`MAX_SEAL_KEY_ID_BYTES`], no control
    /// characters). An all-zero key is refused: it is never a real secret.
    pub fn new(id: impl Into<String>, bytes: [u8; SEAL_KEY_LEN]) -> Result<Self, SealStateError> {
        let id = id.into();
        if id.is_empty() || id.len() > MAX_SEAL_KEY_ID_BYTES || id.chars().any(char::is_control) {
            return Err(SealStateError::InvalidKey(format!(
                "key id must be 1..={MAX_SEAL_KEY_ID_BYTES} bytes without control characters"
            )));
        }
        if bytes.iter().all(|b| *b == 0) {
            return Err(SealStateError::InvalidKey(
                "key must not be all zero bytes".to_owned(),
            ));
        }
        Ok(Self { id, bytes })
    }

    /// [`Self::new`] from a slice that must be exactly [`SEAL_KEY_LEN`] bytes long.
    pub fn from_slice(id: impl Into<String>, bytes: &[u8]) -> Result<Self, SealStateError> {
        let bytes: [u8; SEAL_KEY_LEN] = bytes.try_into().map_err(|_| {
            SealStateError::InvalidKey(format!(
                "key must be exactly {SEAL_KEY_LEN} bytes, got {}",
                bytes.len()
            ))
        })?;
        Self::new(id, bytes)
    }

    /// The public key id stored in every envelope sealed with this key.
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl fmt::Debug for SealKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealKey")
            .field("id", &self.id)
            .field("bytes", &"<redacted>")
            .finish()
    }
}

/// What the Inspector shows about sealed state bytes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SealStatus {
    /// The bytes are a well-formed `MRSE` envelope.
    pub sealed: bool,
    /// `MRSE` format version (`0` when not sealed).
    pub version: u32,
    /// Key id from the envelope header (`""` when not sealed).
    pub key_id: String,
    /// The HMAC tag was checked with the right key and matched. Header fields are only
    /// trustworthy when this is `true`.
    pub verified: bool,
    /// Plugin the state was sealed for (`""` when not sealed or not ours).
    pub plugin: String,
    /// Caller-supplied seal time in milliseconds.
    pub created_at_ms: u64,
}

/// Why plugin state could not be sealed or opened. Messages never contain key bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealStateError {
    InvalidKey(String),
    /// The `MRSE` layer refused: malformed envelope, wrong key, or tampered bytes
    /// ([`SealError::AuthenticationFailed`]).
    Seal(SealError),
    /// The envelope is authentic but was sealed for another plugin.
    WrongPlugin {
        expected: String,
        actual: String,
    },
    /// The envelope names a key id none of the offered keys has.
    UnknownKeyId(String),
    /// The authenticated payload is not a state envelope.
    Payload(String),
}

impl SealStateError {
    /// The bytes were tampered with or opened with the wrong key.
    pub const fn is_authentication_failure(&self) -> bool {
        matches!(self, Self::Seal(SealError::AuthenticationFailed))
    }
}

impl fmt::Display for SealStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey(msg) => write!(f, "invalid seal key: {msg}"),
            Self::Seal(err) => write!(f, "sealed state: {err}"),
            Self::WrongPlugin { expected, actual } => write!(
                f,
                "sealed state belongs to plugin `{actual}`, not `{expected}`"
            ),
            Self::UnknownKeyId(id) => write!(f, "sealed state uses unknown key id `{id}`"),
            Self::Payload(msg) => write!(f, "sealed state payload: {msg}"),
        }
    }
}

impl std::error::Error for SealStateError {}

impl From<SealError> for SealStateError {
    fn from(err: SealError) -> Self {
        Self::Seal(err)
    }
}

fn workflow_id(plugin: &str) -> String {
    format!("{SEALED_STATE_WORKFLOW_PREFIX}{plugin}")
}

/// Seal `state` for `plugin` with `key`, stamped with the caller's `created_at_ms`.
pub fn seal_state(
    plugin: &str,
    state: &StateEnvelope,
    key: &SealKey,
    created_at_ms: u64,
) -> Result<Vec<u8>, SealStateError> {
    let payload = serde_json::to_vec(state).map_err(|e| SealStateError::Payload(e.to_string()))?;
    let meta = SealMeta::new(key.id.clone(), workflow_id(plugin), created_at_ms);
    Ok(seal_checkpoint(&payload, &key.bytes, &meta)?)
}

/// Verify `sealed` with `key` and return the state it holds for `plugin`, with a verified
/// [`SealStatus`]. Fails cleanly on tampering, a wrong key, or another plugin's state.
pub fn open_state(
    plugin: &str,
    sealed: &[u8],
    key: &SealKey,
) -> Result<(StateEnvelope, SealStatus), SealStateError> {
    let (meta, payload) = open_sealed_checkpoint(sealed, &key.bytes, None)?;
    let owner = meta
        .workflow_id
        .strip_prefix(SEALED_STATE_WORKFLOW_PREFIX)
        .unwrap_or_default();
    if owner != plugin {
        return Err(SealStateError::WrongPlugin {
            expected: plugin.to_owned(),
            actual: owner.to_owned(),
        });
    }
    let state: StateEnvelope =
        serde_json::from_slice(&payload).map_err(|e| SealStateError::Payload(e.to_string()))?;
    let status = SealStatus {
        sealed: true,
        version: u32::from(SEALED_FORMAT_VERSION),
        key_id: meta.key_id,
        verified: true,
        plugin: owner.to_owned(),
        created_at_ms: meta.created_at_ms,
    };
    Ok((state, status))
}

/// [`open_state`] with the key whose id the envelope names, for key rotation.
pub fn open_state_with_keys(
    plugin: &str,
    sealed: &[u8],
    keys: &[SealKey],
) -> Result<(StateEnvelope, SealStatus), SealStateError> {
    let meta = inspect_sealed_checkpoint(sealed)?;
    let key = keys
        .iter()
        .find(|k| k.id == meta.key_id)
        .ok_or(SealStateError::UnknownKeyId(meta.key_id))?;
    open_state(plugin, sealed, key)
}

/// Read the header of `sealed` without a key. The result is never `verified`, and its
/// fields must not be trusted until [`open_state`] succeeds.
pub fn inspect_sealed_state(sealed: &[u8]) -> SealStatus {
    if !is_sealed_checkpoint(sealed) {
        return SealStatus::default();
    }
    match inspect_sealed_checkpoint(sealed) {
        Ok(meta) => SealStatus {
            sealed: true,
            version: u32::from(SEALED_FORMAT_VERSION),
            plugin: meta
                .workflow_id
                .strip_prefix(SEALED_STATE_WORKFLOW_PREFIX)
                .unwrap_or_default()
                .to_owned(),
            key_id: meta.key_id,
            verified: false,
            created_at_ms: meta.created_at_ms,
        },
        Err(_) => SealStatus::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-only key material; production keys always come from the caller.
    fn key(id: &str, fill: u8) -> SealKey {
        let mut bytes = [fill; SEAL_KEY_LEN];
        bytes[0] = 0xA5;
        SealKey::new(id, bytes).unwrap()
    }

    fn state() -> StateEnvelope {
        StateEnvelope {
            version: 3,
            json: r#"{"tab":"providers","selected":"claude"}"#.to_owned(),
        }
    }

    #[test]
    fn sealed_state_round_trips_with_the_right_key() {
        let k = key("k1", 7);
        let sealed = seal_state("agent_studio", &state(), &k, 1_700_000_000_000).unwrap();
        assert!(sealed.starts_with(b"MRSE"));
        let (opened, status) = open_state("agent_studio", &sealed, &k).unwrap();
        assert_eq!(opened, state());
        assert_eq!(
            status,
            SealStatus {
                sealed: true,
                version: 1,
                key_id: "k1".to_owned(),
                verified: true,
                plugin: "agent_studio".to_owned(),
                created_at_ms: 1_700_000_000_000,
            }
        );
    }

    #[test]
    fn tampered_bytes_fail_verification_cleanly() {
        let k = key("k1", 7);
        let sealed = seal_state("agent_studio", &state(), &k, 1).unwrap();
        // Flip one bit in every position of the payload and the tag: each must fail.
        for i in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[i] ^= 0x01;
            let err = open_state("agent_studio", &bad, &k).unwrap_err();
            assert!(
                matches!(err, SealStateError::Seal(_)),
                "byte {i}: unexpected {err:?}"
            );
        }
        // A flipped payload byte is an authentication failure, not a decode error.
        let mut bad = sealed.clone();
        let payload_byte = sealed.len() - 33;
        bad[payload_byte] ^= 0x40;
        assert!(
            open_state("agent_studio", &bad, &k)
                .unwrap_err()
                .is_authentication_failure()
        );
        // Truncation and trailing bytes are refused too.
        assert!(open_state("agent_studio", &sealed[..sealed.len() - 1], &k).is_err());
        let mut long = sealed.clone();
        long.push(0);
        assert!(open_state("agent_studio", &long, &k).is_err());
    }

    #[test]
    fn the_wrong_key_or_plugin_is_refused() {
        let k = key("k1", 7);
        let sealed = seal_state("agent_studio", &state(), &k, 1).unwrap();
        let wrong = key("k1", 8);
        assert!(
            open_state("agent_studio", &sealed, &wrong)
                .unwrap_err()
                .is_authentication_failure()
        );
        assert_eq!(
            open_state("projects", &sealed, &k).unwrap_err(),
            SealStateError::WrongPlugin {
                expected: "projects".to_owned(),
                actual: "agent_studio".to_owned(),
            }
        );
    }

    #[test]
    fn key_rotation_picks_the_key_named_in_the_envelope() {
        let old = key("2026-01", 1);
        let new = key("2026-12", 2);
        let sealed = seal_state("agent_studio", &state(), &old, 5).unwrap();
        let keys = [new.clone(), old];
        let (opened, status) = open_state_with_keys("agent_studio", &sealed, &keys).unwrap();
        assert_eq!(opened, state());
        assert_eq!(status.key_id, "2026-01");
        assert_eq!(
            open_state_with_keys("agent_studio", &sealed, &[new]).unwrap_err(),
            SealStateError::UnknownKeyId("2026-01".to_owned())
        );
    }

    #[test]
    fn inspection_reads_the_header_without_trusting_it() {
        let sealed = seal_state("agent_studio", &state(), &key("k9", 3), 42).unwrap();
        let status = inspect_sealed_state(&sealed);
        assert!(status.sealed && !status.verified);
        assert_eq!(
            (
                status.version,
                status.key_id.as_str(),
                status.plugin.as_str()
            ),
            (1, "k9", "agent_studio")
        );
        assert_eq!(status.created_at_ms, 42);
        assert_eq!(
            inspect_sealed_state(b"{\"version\":1}"),
            SealStatus::default()
        );
        assert_eq!(inspect_sealed_state(b"MRSE"), SealStatus::default());
    }

    #[test]
    fn keys_are_validated_and_never_printed() {
        let k = key("visible-id", 0x42);
        let printed = format!("{k:?}");
        assert!(printed.contains("visible-id") && printed.contains("<redacted>"));
        assert!(
            !printed.contains("66") && !printed.contains("0x42"),
            "{printed}"
        );
        assert!(SealKey::new("zero", [0; SEAL_KEY_LEN]).is_err());
        assert!(SealKey::new("", [1; SEAL_KEY_LEN]).is_err());
        assert!(SealKey::new("bad\nid", [1; SEAL_KEY_LEN]).is_err());
        assert!(SealKey::from_slice("short", &[1; 16]).is_err());
        assert!(SealKey::from_slice("ok", &[1; SEAL_KEY_LEN]).is_ok());
        let err = SealKey::from_slice("short", &[9; 31])
            .unwrap_err()
            .to_string();
        assert!(err.contains("32 bytes"), "{err}");
    }
}

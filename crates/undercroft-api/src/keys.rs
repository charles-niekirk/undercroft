//! Client API keys: generation, parsing, Argon2id hashing and the `api_keys` table.
//!
//! A key reads `uc_live_<public id>_<secret>`:
//!
//! - The public id is 12 lowercase hex digits (48 random bits). It is stored in
//!   clear and is unique, so a request finds its key with one indexed lookup and
//!   pays for one hash check, never a scan.
//! - The secret is 64 lowercase hex digits: 256 bits from the operating
//!   system's CSPRNG. Only its Argon2id hash is stored.
//!
//! The full key exists only in [`ApiKey`], which never prints its secret
//! through `Debug`. `undercroft keys create` shows it once.

use std::{
    fmt::{self, Write as _},
    num::NonZeroU32,
    sync::LazyLock,
};

use argon2::{Algorithm, Argon2, Params, PasswordHasher as _, PasswordVerifier as _, Version};
use sqlx::{FromRow, PgPool, Row as _, postgres::PgRow};
use time::OffsetDateTime;
use zeroize::Zeroizing;

/// Every key starts with this, so leaked keys are recognisable in code and logs.
pub const PREFIX: &str = "uc_live_";

const PUBLIC_ID_BYTES: usize = 6;
const SECRET_BYTES: usize = 32;
const NAME_MAX_CHARS: usize = 200;

/// How many times `create` draws a fresh public id when one is already taken.
const CREATE_ATTEMPTS: usize = 3;

/// A client API key, secret included.
///
/// `Debug` shows the public id only. The full key is available through
/// [`expose`](Self::expose), which exists to show a new key to its owner once.
/// The secret is zeroed when the key is dropped. There is deliberately no
/// `Clone` or `PartialEq`.
pub struct ApiKey {
    public_id: String,
    secret: Zeroizing<String>,
}

impl ApiKey {
    /// A new random key from the operating system's CSPRNG.
    pub fn generate() -> Result<Self, KeyError> {
        Ok(Self {
            public_id: random_hex::<PUBLIC_ID_BYTES>()?.as_str().to_owned(),
            secret: random_hex::<SECRET_BYTES>()?,
        })
    }

    /// Parses `uc_live_<12 hex digits>_<64 hex digits>`, or returns `None`.
    pub fn parse(token: &str) -> Option<Self> {
        let (public_id, secret) = token.strip_prefix(PREFIX)?.split_once('_')?;
        let well_formed = |part: &str, bytes: usize| {
            part.len() == bytes * 2
                && part
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        (well_formed(public_id, PUBLIC_ID_BYTES) && well_formed(secret, SECRET_BYTES)).then(|| {
            Self {
                public_id: public_id.to_owned(),
                secret: Zeroizing::new(secret.to_owned()),
            }
        })
    }

    /// The part of the key that identifies it. Not a secret.
    pub fn public_id(&self) -> &str {
        &self.public_id
    }

    /// The full key, secret included, zeroed when dropped. Show it to the
    /// key's owner once, and never log it.
    pub fn expose(&self) -> Zeroizing<String> {
        // Sized up front, so no reallocation leaves a copy behind.
        let mut full = Zeroizing::new(String::with_capacity(
            PREFIX.len() + self.public_id.len() + 1 + self.secret.len(),
        ));
        full.push_str(PREFIX);
        full.push_str(&self.public_id);
        full.push('_');
        full.push_str(&self.secret);
        full
    }

    pub(crate) fn secret(&self) -> &[u8] {
        self.secret.as_bytes()
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiKey")
            .field("public_id", &self.public_id)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// `N` random bytes from the OS CSPRNG, as lowercase hex. Both are zeroed
/// when dropped.
fn random_hex<const N: usize>() -> Result<Zeroizing<String>, KeyError> {
    let mut bytes = Zeroizing::new([0u8; N]);
    getrandom::fill(bytes.as_mut_slice()).map_err(|error| KeyError::Random(error.to_string()))?;
    // Sized up front, so no reallocation leaves a copy behind.
    let mut hex = Zeroizing::new(String::with_capacity(N * 2));
    for b in bytes.iter() {
        let _ = write!(hex, "{b:02x}");
    }
    Ok(hex)
}

/// Argon2id with the OWASP-recommended cost (19 MiB, 2 passes, 1 lane).
fn argon2() -> Argon2<'static> {
    Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::DEFAULT)
}

/// The PHC string of `secret`'s Argon2id hash, with a fresh random salt.
pub(crate) fn hash_secret(secret: &[u8]) -> Result<String, KeyError> {
    argon2()
        .hash_password(secret)
        .map(|hash| hash.to_string())
        .map_err(|error| KeyError::Hash(error.to_string()))
}

/// Whether `secret` matches the PHC string `hash`. Argon2's own comparison of
/// the outputs is constant-time. A malformed hash never matches.
pub(crate) fn verify_secret(secret: &[u8], hash: &str) -> bool {
    argon2().verify_password(secret, hash).is_ok()
}

/// The hash checked when a request names a public id that does not exist, so
/// an unknown key costs the same hash check as a known one.
///
/// Computed once, at startup ([`crate::router`] forces it). It panics rather
/// than fall back to something cheaper, which would make unknown keys
/// measurably faster than known ones.
pub(crate) static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| {
    let secret = random_hex::<SECRET_BYTES>().expect("the OS random number generator works");
    hash_secret(secret.as_bytes()).expect("Argon2id can hash a 64-character secret")
});

/// Why a key could not be made or stored.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    /// The operating system's random number generator failed.
    #[error("the random number generator failed: {0}")]
    Random(String),
    /// Argon2 refused to hash.
    #[error("hashing the key failed: {0}")]
    Hash(String),
    /// The name is empty or too long.
    #[error("a key's name must be 1 to {NAME_MAX_CHARS} characters")]
    InvalidName,
    /// The rate is above what the table can hold.
    #[error("a key's rate per minute must be 1 to {}", i32::MAX)]
    InvalidRate,
    /// Every public id drawn was taken. Vanishingly unlikely.
    #[error("could not draw an unused public id")]
    Exhausted,
    /// The database failed.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// A key as `keys list` shows it: never its secret or hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRecord {
    /// The key's public id, the part after `uc_live_`.
    pub public_id: String,
    /// What the key is for, given at `keys create`.
    pub name: String,
    /// The key's own rate limit, in requests a minute. `None` means the
    /// server's `UNDERCROFT_API_KEY_RATE_PER_MINUTE`.
    pub rate_per_minute: Option<NonZeroU32>,
    pub created_at: OffsetDateTime,
    /// When the key was revoked, if it was.
    pub revoked_at: Option<OffsetDateTime>,
}

/// The `api_keys` columns a [`KeyRecord`] is read from, as a literal so the
/// queries stay static strings.
macro_rules! record_columns {
    () => {
        "public_id, name, rate_per_minute, created_at, revoked_at"
    };
}

impl FromRow<'_, PgRow> for KeyRecord {
    fn from_row(row: &PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            public_id: row.try_get("public_id")?,
            name: row.try_get("name")?,
            rate_per_minute: rate(row.try_get("rate_per_minute")?),
            created_at: row.try_get("created_at")?,
            revoked_at: row.try_get("revoked_at")?,
        })
    }
}

/// A `rate_per_minute` cell as a rate. The table allows only positive values.
fn rate(cell: Option<i32>) -> Option<NonZeroU32> {
    cell.and_then(|v| u32::try_from(v).ok())
        .and_then(NonZeroU32::new)
}

/// What `revoke` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Revoked {
    /// The key was live and is now revoked.
    Now(KeyRecord),
    /// The key had already been revoked.
    Already(KeyRecord),
    /// No key has this public id.
    NotFound,
}

/// A key's row, as authentication needs it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct StoredKey {
    pub(crate) id: i64,
    pub(crate) secret_hash: String,
    pub(crate) revoked: bool,
    rate_per_minute: Option<i32>,
}

impl StoredKey {
    /// The key's own rate, or `None` for the server default.
    pub(crate) fn rate_per_minute(&self) -> Option<NonZeroU32> {
        rate(self.rate_per_minute)
    }
}

/// Generates a key named `name`, stores its hash, and returns the key with its
/// record. The returned [`ApiKey`] is the only copy of the secret.
///
/// `rate_per_minute` is the key's own rate limit; `None` leaves it on the
/// server's default.
pub async fn create(
    pool: &PgPool,
    name: &str,
    rate_per_minute: Option<NonZeroU32>,
) -> Result<(ApiKey, KeyRecord), KeyError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX_CHARS {
        return Err(KeyError::InvalidName);
    }
    let rate = rate_per_minute
        .map(|rate| i32::try_from(rate.get()))
        .transpose()
        .map_err(|_| KeyError::InvalidRate)?;
    for _ in 0..CREATE_ATTEMPTS {
        let key = ApiKey::generate()?;
        let secret = key.secret.clone();
        let hash = tokio::task::spawn_blocking(move || hash_secret(secret.as_bytes()))
            .await
            .map_err(|error| KeyError::Hash(error.to_string()))??;
        let inserted = sqlx::query_as::<_, KeyRecord>(concat!(
            "INSERT INTO api_keys (public_id, name, secret_hash, rate_per_minute) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (public_id) DO NOTHING \
             RETURNING ",
            record_columns!()
        ))
        .bind(key.public_id())
        .bind(name)
        .bind(&hash)
        .bind(rate)
        .fetch_optional(pool)
        .await?;
        if let Some(record) = inserted {
            return Ok((key, record));
        }
    }
    Err(KeyError::Exhausted)
}

/// Every key, oldest first.
pub async fn list(pool: &PgPool) -> Result<Vec<KeyRecord>, KeyError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        record_columns!(),
        " FROM api_keys ORDER BY id"
    ))
    .fetch_all(pool)
    .await?)
}

/// Revokes the key with this public id. Requests with it fail from then on.
pub async fn revoke(pool: &PgPool, public_id: &str) -> Result<Revoked, KeyError> {
    let revoked = sqlx::query_as::<_, KeyRecord>(concat!(
        "UPDATE api_keys SET revoked_at = now() \
         WHERE public_id = $1 AND revoked_at IS NULL \
         RETURNING ",
        record_columns!()
    ))
    .bind(public_id)
    .fetch_optional(pool)
    .await?;
    if let Some(record) = revoked {
        return Ok(Revoked::Now(record));
    }
    let existing = sqlx::query_as::<_, KeyRecord>(concat!(
        "SELECT ",
        record_columns!(),
        " FROM api_keys WHERE public_id = $1"
    ))
    .bind(public_id)
    .fetch_optional(pool)
    .await?;
    Ok(existing.map_or(Revoked::NotFound, Revoked::Already))
}

/// The key with this public id, if there is one.
pub(crate) async fn find(pool: &PgPool, public_id: &str) -> Result<Option<StoredKey>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, secret_hash, revoked_at IS NOT NULL AS revoked, rate_per_minute \
         FROM api_keys WHERE public_id = $1",
    )
    .bind(public_id)
    .fetch_optional(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::{ApiKey, DUMMY_HASH, PREFIX, hash_secret, verify_secret};

    #[test]
    fn generated_keys_have_the_documented_shape_and_parse_back() {
        let key = ApiKey::generate().unwrap();
        let full = key.expose();

        assert!(full.starts_with(PREFIX));
        assert_eq!(full.len(), PREFIX.len() + 12 + 1 + 64);
        let parsed = ApiKey::parse(&full).unwrap();
        assert_eq!(parsed.public_id(), key.public_id());
        assert_eq!(*parsed.expose(), *full);
    }

    #[test]
    fn generated_keys_differ() {
        let a = ApiKey::generate().unwrap();
        let b = ApiKey::generate().unwrap();

        assert_ne!(a.public_id(), b.public_id());
        assert_ne!(*a.secret, *b.secret);
    }

    #[test]
    fn malformed_keys_do_not_parse() {
        let id = "0123456789ab";
        let secret = "f".repeat(64);
        assert!(ApiKey::parse(&format!("uc_live_{id}_{secret}")).is_some());

        for token in [
            String::new(),
            "uc_live_".to_owned(),
            format!("uc_test_{id}_{secret}"),
            format!("{id}_{secret}"),
            format!("uc_live_{id}{secret}"),
            format!("uc_live_{id}_{}", &secret[1..]),
            format!("uc_live_{id}_{secret}0"),
            format!("uc_live_0123456789a_{secret}"),
            format!("uc_live_0123456789AB_{secret}"),
            format!("uc_live_{id}_{}", "F".repeat(64)),
            format!("uc_live_{id}_{}g", "f".repeat(63)),
            format!("uc_live_{id}_{secret} "),
            format!("uc_live_{id}_{}_{}", &secret[..32], &secret[33..]),
        ] {
            assert!(ApiKey::parse(&token).is_none(), "{token:?}");
        }
    }

    #[test]
    fn debug_never_shows_the_secret() {
        let key = ApiKey::generate().unwrap();
        let debug = format!("{key:?}");

        assert!(debug.contains(key.public_id()), "{debug}");
        assert!(!debug.contains(key.secret.as_str()), "{debug}");
    }

    #[test]
    fn hashes_are_salted_argon2id_and_verify_only_their_secret() {
        let secret = b"not-a-real-secret-only-a-test-value";
        let hash = hash_secret(secret).unwrap();

        assert!(
            hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{hash}"
        );
        assert!(!hash.contains("not-a-real-secret"));
        assert_ne!(hash, hash_secret(secret).unwrap(), "salts must differ");
        assert!(verify_secret(secret, &hash));
        assert!(!verify_secret(
            b"not-a-real-secret-only-a-test-valuf",
            &hash
        ));
        assert!(!verify_secret(secret, "not a PHC string"));
        assert!(!verify_secret(secret, &DUMMY_HASH));
    }
}

//! The `api_keys` table: create, list and revoke.

use sqlx::PgPool;
use undercroft_api::keys::{self, ApiKey, KeyError, Revoked};

#[sqlx::test(migrations = "../../migrations")]
async fn create_stores_only_a_hash_and_returns_the_key_once(pool: PgPool) {
    let (key, record) = keys::create(&pool, "  test client  ", None).await.unwrap();

    assert_eq!(record.name, "test client");
    assert_eq!(record.public_id, key.public_id());
    assert_eq!(record.revoked_at, None);
    let parsed = ApiKey::parse(&key.expose()).unwrap();
    assert_eq!(parsed.public_id(), key.public_id());

    let full = key.expose();
    let secret = full.rsplit('_').next().unwrap();
    let (public_id, hash): (String, String) =
        sqlx::query_as("SELECT public_id, secret_hash FROM api_keys")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(public_id, key.public_id());
    assert!(hash.starts_with("$argon2id$"), "{hash}");
    assert!(!hash.contains(secret));
}

#[sqlx::test(migrations = "../../migrations")]
async fn names_must_be_given(pool: PgPool) {
    for name in ["", "   ", &"x".repeat(201)] {
        assert!(matches!(
            keys::create(&pool, name, None).await,
            Err(KeyError::InvalidName)
        ));
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn list_shows_every_key_oldest_first(pool: PgPool) {
    let (first, _) = keys::create(&pool, "first", None).await.unwrap();
    let (second, _) = keys::create(&pool, "second", None).await.unwrap();

    let listed = keys::list(&pool).await.unwrap();

    let ids: Vec<_> = listed.iter().map(|r| r.public_id.as_str()).collect();
    assert_eq!(ids, [first.public_id(), second.public_id()]);
}

#[sqlx::test(migrations = "../../migrations")]
async fn revoke_marks_a_key_once(pool: PgPool) {
    let (key, _) = keys::create(&pool, "test client", None).await.unwrap();

    let Revoked::Now(record) = keys::revoke(&pool, key.public_id()).await.unwrap() else {
        panic!("expected the key to be revoked now");
    };
    assert!(record.revoked_at.is_some());
    assert!(matches!(
        keys::revoke(&pool, key.public_id()).await.unwrap(),
        Revoked::Already(again) if again.revoked_at == record.revoked_at
    ));
    assert_eq!(
        keys::revoke(&pool, "0123456789ab").await.unwrap(),
        Revoked::NotFound
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn a_key_can_have_its_own_rate(pool: PgPool) {
    let rate = std::num::NonZeroU32::new(120);
    let (key, record) = keys::create(&pool, "busy client", rate).await.unwrap();
    assert_eq!(record.rate_per_minute, rate);

    let listed = keys::list(&pool).await.unwrap();
    assert_eq!(listed[0].public_id, key.public_id());
    assert_eq!(listed[0].rate_per_minute, rate);

    let too_fast = std::num::NonZeroU32::new(u32::MAX);
    assert!(matches!(
        keys::create(&pool, "too fast", too_fast).await,
        Err(KeyError::InvalidRate)
    ));
}

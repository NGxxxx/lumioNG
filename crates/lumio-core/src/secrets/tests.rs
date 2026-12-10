use crate::error::AppError;
use crate::registry::tests::conn;
use crate::vault::{self, Vault, VaultSession};
use std::collections::HashMap;
use super::*;
use super::memory::MemoryStore;
use super::named::{atlas_path, csfle_path, tokens_path};

fn with_pw(id: u32, pw: &str) -> SavedConnection {
    let mut c = conn(id);
    c.password_enc = pw.into();
    c
}

#[test]
fn saving_moves_secrets_out_of_the_file() {
    let store = MemoryStore::default();
    let after = vec![with_pw(1, "enc-pw"), conn(2)];
    let file = sync(&[], &after, &Locked::new(), &store);
    assert!(file[0].secrets_in_keychain);
    assert_eq!(file[0].password_enc, "");
    assert!(!file[1].secrets_in_keychain); // nothing secret, nothing stored
    assert!(store.items.borrow()[&1].contains("enc-pw"));
    assert!(!store.items.borrow().contains_key(&2));
}

#[test]
fn proxy_password_and_aws_token_go_to_the_store_and_come_back() {
    let store = MemoryStore::default();
    let mut c = conn(1);
    c.proxy_password_enc = "enc-proxy".into();
    c.aws_session_token_enc = "enc-token".into();
    let file = sync(&[], &[c], &Locked::new(), &store);
    assert_eq!((file[0].proxy_password_enc.as_str(), file[0].aws_session_token_enc.as_str()), ("", ""));
    assert!(file[0].secrets_in_keychain);
    let mut loaded = file;
    fill(&mut loaded, &store);
    assert_eq!((loaded[0].proxy_password_enc.as_str(), loaded[0].aws_session_token_enc.as_str()), ("enc-proxy", "enc-token"));
}

#[test]
fn loading_fills_secrets_back() {
    let store = MemoryStore::default();
    let mut list = sync(&[], &[with_pw(1, "enc-pw")], &Locked::new(), &store);
    let locked = fill(&mut list, &store);
    assert!(locked.is_empty());
    assert_eq!(list[0].password_enc, "enc-pw");
    assert!(list[0].secrets_in_keychain);
}

#[test]
fn unchanged_secrets_are_not_rewritten() {
    let store = MemoryStore::default();
    let mut loaded = sync(&[], &[with_pw(1, "a")], &Locked::new(), &store);
    let locked = fill(&mut loaded, &store);
    let mut touched = loaded.clone();
    touched[0].last_connected_at = Some(5);
    sync(&loaded, &touched, &locked, &store);
    assert_eq!(*store.writes.borrow(), 1);
}

#[test]
fn changing_clearing_and_deleting_update_the_store() {
    let store = MemoryStore::default();
    let mut loaded = sync(&[], &[with_pw(1, "a"), with_pw(2, "b")], &Locked::new(), &store);
    fill(&mut loaded, &store);

    let mut changed = loaded.clone();
    changed[0].password_enc = "a2".into();
    changed[1].password_enc = String::new();
    let file = sync(&loaded, &changed, &Locked::new(), &store);
    assert!(store.items.borrow()[&1].contains("a2"));
    assert!(!store.items.borrow().contains_key(&2));
    assert!(!file[1].secrets_in_keychain);

    let mut reloaded = file.clone();
    fill(&mut reloaded, &store);
    let removed: Vec<_> = reloaded.iter().filter(|c| c.id != 1).cloned().collect();
    sync(&reloaded, &removed, &Locked::new(), &store);
    assert!(store.items.borrow().is_empty());
}

#[test]
fn unavailable_store_keeps_secrets_in_the_file() {
    let store = MemoryStore { broken: true, ..Default::default() };
    let file = sync(&[], &[with_pw(1, "enc-pw")], &Locked::new(), &store);
    assert!(!file[0].secrets_in_keychain);
    assert_eq!(file[0].password_enc, "enc-pw");
    assert!(!needs_migration(&file, &store));
}

#[test]
fn a_locked_credential_survives_an_unrelated_save() {
    let good = MemoryStore::default();
    let stored = sync(&[], &[with_pw(1, "a")], &Locked::new(), &good);
    // Next launch the store can't be read: the connection loads without its secret…
    let locked_store = MemoryStore { broken: true, ..Default::default() };
    let mut loaded = stored.clone();
    let locked = fill(&mut loaded, &locked_store);
    assert!(locked.contains(&1));
    assert_eq!(loaded[0].password_enc, "");
    // …and saving (e.g. a touch) must not drop the flag or the credential.
    let file = sync(&loaded, &loaded, &locked, &locked_store);
    assert!(file[0].secrets_in_keychain);
}

#[test]
fn missing_credential_drops_the_flag() {
    let store = MemoryStore::default();
    let mut list = vec![conn(1)];
    list[0].secrets_in_keychain = true;
    fill(&mut list, &store);
    assert!(!list[0].secrets_in_keychain);
}

#[test]
fn migration_is_needed_only_for_file_secrets_with_a_store() {
    let store = MemoryStore::default();
    assert!(needs_migration(&[with_pw(1, "x")], &store));
    assert!(!needs_migration(&[conn(1)], &store));
    let migrated = sync(&[with_pw(1, "x")], &[with_pw(1, "x")], &Locked::new(), &store);
    assert!(!needs_migration(&migrated, &store));
    assert_eq!(migrated[0].password_enc, "");
}

/// Against the real platform store: `cargo test os_keychain -- --ignored` (on Linux, inside a
/// D-Bus session with an unlocked Secret Service such as gnome-keyring).
#[test]
#[ignore]
fn os_keychain_roundtrip() {
    let store = OsKeychain;
    assert!(store.available(), "no credential store");
    let id = 4_000_000_000;
    store.delete(id).unwrap();
    assert_eq!(store.get(id).unwrap(), None);
    store.set(id, "{\"passwordEnc\":\"x\"}").unwrap();
    assert_eq!(store.get(id).unwrap().as_deref(), Some("{\"passwordEnc\":\"x\"}"));
    store.set(id, "second").unwrap();
    assert_eq!(store.get(id).unwrap().as_deref(), Some("second"));
    store.delete(id).unwrap();
    store.delete(id).unwrap(); // deleting twice is fine
    assert_eq!(store.get(id).unwrap(), None);
}

fn token_ctx<'a>(name: &str, session: &'a VaultSession) -> VaultCtx<'a> {
    let dir = std::env::temp_dir().join(format!("lumiong_oidc_tokens_{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    VaultCtx { path: dir.join("vault.json"), session }
}

#[test]
fn oidc_refresh_token_lives_in_the_keychain_under_its_own_account() {
    let store = MemoryStore::default();
    let session = VaultSession::default();
    let ctx = token_ctx("keychain", &session);
    assert_eq!(oidc_token_load(&store, &ctx, 7), None);
    assert_eq!(oidc_token_save(&store, &ctx, 7, "rt-1"), TokenOutcome::Keychain);
    assert_eq!(oidc_token_load(&store, &ctx, 7).as_deref(), Some("rt-1"));
    // The connection secrets credential is a different account: untouched.
    assert!(store.items.borrow().is_empty());
    oidc_token_forget(&store, &ctx, 7);
    assert_eq!(oidc_token_load(&store, &ctx, 7), None);
    assert_eq!(token_account(7), "oidc-refresh-7");
}

#[test]
fn oidc_refresh_token_is_sealed_by_an_unlocked_vault_when_there_is_no_keychain() {
    let store = MemoryStore { broken: true, ..Default::default() };
    let session = VaultSession::default();
    let ctx = token_ctx("sealed", &session);
    let (vault, _) = Vault::create("correct horse").unwrap();
    session.set(vault);
    assert_eq!(oidc_token_save(&store, &ctx, 3, "rt-secret"), TokenOutcome::Vault);
    let on_disk = std::fs::read_to_string(tokens_path(&ctx)).unwrap();
    assert!(!on_disk.contains("rt-secret") && on_disk.contains("vault:v1:"), "{on_disk}");
    assert_eq!(oidc_token_load(&store, &ctx, 3).as_deref(), Some("rt-secret"));
    // Locked again: unreadable, but it can still be forgotten.
    session.clear();
    assert_eq!(oidc_token_load(&store, &ctx, 3), None);
    oidc_token_forget(&store, &ctx, 3);
    assert!(!tokens_path(&ctx).exists());
}

#[test]
fn oidc_refresh_token_is_not_persisted_with_a_locked_or_missing_vault() {
    let store = MemoryStore { broken: true, ..Default::default() };
    let session = VaultSession::default();
    let ctx = token_ctx("locked", &session);
    assert_eq!(oidc_token_save(&store, &ctx, 1, "rt"), TokenOutcome::NotPersisted("no master password is set up"));
    let (vault, file) = Vault::create("pw-123456").unwrap();
    vault::write_file(&ctx.path, &file).unwrap();
    drop(vault);
    assert_eq!(oidc_token_save(&store, &ctx, 1, "rt"), TokenOutcome::NotPersisted("the vault is locked"));
    assert!(!tokens_path(&ctx).exists());
}

#[test]
fn vault_reset_also_deletes_the_sealed_oidc_tokens() {
    let store = MemoryStore { broken: true, ..Default::default() };
    let session = VaultSession::default();
    let ctx = token_ctx("reset", &session);
    let (vault, file) = Vault::create("pw-123456").unwrap();
    vault::write_file(&ctx.path, &file).unwrap();
    session.set(vault);
    assert_eq!(oidc_token_save(&store, &ctx, 2, "rt"), TokenOutcome::Vault);
    assert!(tokens_path(&ctx).exists());
    let reg = ctx.path.with_file_name("connections.json");
    vault_reset(&ctx, &reg).unwrap();
    assert!(!tokens_path(&ctx).exists() && !ctx.path.exists());
}

struct NamedMem {
    available: bool,
    items: std::cell::RefCell<HashMap<String, String>>,
}
impl NamedSecretStore for NamedMem {
    fn named_available(&self) -> bool {
        self.available
    }
    fn named_get(&self, a: &str) -> Result<Option<String>, String> {
        Ok(self.items.borrow().get(a).cloned())
    }
    fn named_set(&self, a: &str, v: &str) -> Result<(), String> {
        self.items.borrow_mut().insert(a.into(), v.into());
        Ok(())
    }
    fn named_delete(&self, a: &str) -> Result<(), String> {
        self.items.borrow_mut().remove(a);
        Ok(())
    }
}

#[test]
fn atlas_secret_lives_in_the_keychain_under_its_own_account() {
    let store = NamedMem { available: true, items: Default::default() };
    let session = VaultSession::default();
    let ctx = token_ctx("atlas_kc", &session);
    assert!(!atlas_secret_exists(&store, &ctx, "mdb_sa_id_1"));
    assert_eq!(atlas_secret_save(&store, &ctx, "mdb_sa_id_1", "s3cret").unwrap(), AtlasSecretOutcome::Keychain);
    assert_eq!(atlas_secret_load(&store, &ctx, "mdb_sa_id_1").as_deref(), Some("s3cret"));
    assert!(store.items.borrow().contains_key("atlas-sa-mdb_sa_id_1"));
    atlas_secret_forget(&store, &ctx, "mdb_sa_id_1");
    assert_eq!(atlas_secret_load(&store, &ctx, "mdb_sa_id_1"), None);
}

#[test]
fn csfle_credentials_use_their_own_account_and_are_sealed_without_a_keychain() {
    let store = NamedMem { available: true, items: Default::default() };
    let session = VaultSession::default();
    let ctx = token_ctx("csfle_kc", &session);
    assert!(!csfle_secret_exists(&store, &ctx, 5));
    assert_eq!(csfle_secret_save(&store, &ctx, 5, "{\"k\":1}").unwrap(), AtlasSecretOutcome::Keychain);
    assert!(store.items.borrow().contains_key("csfle-5"));
    assert_eq!(csfle_secret_load(&store, &ctx, 5).as_deref(), Some("{\"k\":1}"));
    csfle_secret_forget(&store, &ctx, 5);
    assert_eq!(csfle_secret_load(&store, &ctx, 5), None);

    let nokc = NamedMem { available: false, items: Default::default() };
    let ctx = token_ctx("csfle_vault", &session);
    assert!(matches!(csfle_secret_save(&nokc, &ctx, 5, "TOPSECRET"), Err(AppError::Vault(c)) if c == "vault_uninitialized"));
    let (vault, file) = Vault::create("correct horse").unwrap();
    vault::write_file(&ctx.path, &file).unwrap();
    session.set(vault);
    assert_eq!(csfle_secret_save(&nokc, &ctx, 5, "TOPSECRET").unwrap(), AtlasSecretOutcome::Vault);
    let on_disk = std::fs::read_to_string(csfle_path(&ctx)).unwrap();
    assert!(!on_disk.contains("TOPSECRET") && on_disk.contains("vault:v1:"), "{on_disk}");
    // Atlas and CSFLE files are independent.
    assert!(!atlas_path(&ctx).exists());
    session.clear();
    assert!(csfle_secret_exists(&nokc, &ctx, 5));
    assert_eq!(csfle_secret_load(&nokc, &ctx, 5), None);
    csfle_secret_forget(&nokc, &ctx, 5);
    assert!(!csfle_path(&ctx).exists());
}

#[test]
fn atlas_secret_is_sealed_by_the_vault_and_refused_when_it_cannot_seal() {
    let store = NamedMem { available: false, items: Default::default() };
    let session = VaultSession::default();
    let ctx = token_ctx("atlas_vault", &session);
    let code = |r: Result<AtlasSecretOutcome, AppError>| match r {
        Err(AppError::Vault(c)) => c,
        other => panic!("expected a vault refusal, got {other:?}"),
    };
    assert_eq!(code(atlas_secret_save(&store, &ctx, "id", "s3cret")), "vault_uninitialized");
    let (vault, file) = Vault::create("correct horse").unwrap();
    vault::write_file(&ctx.path, &file).unwrap();
    assert_eq!(code(atlas_secret_save(&store, &ctx, "id", "s3cret")), "vault_locked");
    session.set(vault);
    assert_eq!(atlas_secret_save(&store, &ctx, "id", "s3cret").unwrap(), AtlasSecretOutcome::Vault);
    let on_disk = std::fs::read_to_string(atlas_path(&ctx)).unwrap();
    assert!(!on_disk.contains("s3cret") && on_disk.contains("vault:v1:"), "{on_disk}");
    assert_eq!(atlas_secret_load(&store, &ctx, "id").as_deref(), Some("s3cret"));
    session.clear();
    assert_eq!(atlas_secret_load(&store, &ctx, "id"), None);
    assert!(atlas_secret_exists(&store, &ctx, "id"), "a sealed secret still counts while locked");
    atlas_secret_forget(&store, &ctx, "id");
    assert!(!atlas_path(&ctx).exists());
}

#[test]
fn store_calls_leave_the_tokio_runtime() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
    // On a runtime thread a nested block_on (the zbus Secret Service backend) would panic.
    let nested = rt.block_on(async {
        off_runtime(|| tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async { 7 }))
    });
    assert_eq!(nested, 7);
    assert_eq!(off_runtime(|| 3), 3, "outside a runtime it runs in place");
}

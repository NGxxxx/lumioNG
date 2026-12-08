//! Secrets kept apart from the connection secrets: OIDC refresh tokens, Atlas Service Account
//! client secrets and CSFLE credentials. Each goes to the credential store under its own account, or
//! (without one) sealed by the vault into its own JSON file; never written in the clear.

use super::sealed::VaultCtx;
use super::{guarded_account, OsKeychain, SecretStore, TokenStore};
use crate::error::AppError;
use crate::registry;
use crate::vault;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// ---- OIDC refresh tokens -------------------------------------------------------------------------

/// Where a refresh token ended up.
#[derive(Debug, PartialEq)]
pub enum TokenOutcome {
    Keychain,
    Vault,
    /// Not written anywhere (the caller keeps it in memory for this run). The reason never contains the token.
    NotPersisted(&'static str),
}

pub(super) fn tokens_path(ctx: &VaultCtx) -> PathBuf {
    ctx.path.with_file_name("oidc_tokens.json")
}

/// The stored refresh token of connection `id`: from the credential store, or (without one) opened
/// from the vault when it is unlocked. `None` when absent or unreadable.
pub fn oidc_token_load(store: &dyn TokenStore, ctx: &VaultCtx, id: u32) -> Option<String> {
    if store.available() {
        return store.token_get(id).ok().flatten();
    }
    let sealed = read_named(&tokens_path(ctx)).remove(&id.to_string())?;
    ctx.session.with(|v| v.open(&sealed).ok()).flatten()
}

/// Persists a refresh token: in the credential store, or sealed by the vault when there is no store.
/// A locked or uninitialized vault means it is NOT persisted (never written in the clear).
pub fn oidc_token_save(store: &dyn TokenStore, ctx: &VaultCtx, id: u32, token: &str) -> TokenOutcome {
    if store.available() {
        return match store.token_set(id, token) {
            Ok(()) => TokenOutcome::Keychain,
            Err(_) => TokenOutcome::NotPersisted("the credential store refused the write"),
        };
    }
    if !ctx.session.is_unlocked() {
        return TokenOutcome::NotPersisted(match vault::read_file(&ctx.path) {
            Ok(None) => "no master password is set up",
            _ => "the vault is locked",
        });
    }
    let Some(Ok(sealed)) = ctx.session.with(|v| v.seal(token)) else {
        return TokenOutcome::NotPersisted("the token could not be sealed");
    };
    let mut map = read_named(&tokens_path(ctx));
    map.insert(id.to_string(), sealed);
    match write_named(&tokens_path(ctx), &map) {
        Ok(()) => TokenOutcome::Vault,
        Err(_) => TokenOutcome::NotPersisted("the token file could not be written"),
    }
}

/// Drops the stored refresh token of connection `id` (sign-out, or the connection was deleted). Needs no unlocked vault.
pub fn oidc_token_forget(store: &dyn TokenStore, ctx: &VaultCtx, id: u32) {
    if store.available() {
        let _ = store.token_delete(id);
        return;
    }
    let mut map = read_named(&tokens_path(ctx));
    if map.remove(&id.to_string()).is_some() {
        let _ = write_named(&tokens_path(ctx), &map);
    }
}

// ---- Atlas Service Account secrets ---------------------------------------------------------------

/// Service Account client secrets for the Atlas Admin API: one credential per client id (account
/// `atlas-sa-<clientId>`), apart from every connection secret. Without a credential store the secret
/// is sealed by the vault into `atlas_secrets.json`; a locked or missing vault means it is refused
/// (never written in the clear).
pub trait NamedSecretStore {
    fn named_available(&self) -> bool;
    fn named_get(&self, account: &str) -> Result<Option<String>, String>;
    fn named_set(&self, account: &str, value: &str) -> Result<(), String>;
    fn named_delete(&self, account: &str) -> Result<(), String>;
}

impl NamedSecretStore for OsKeychain {
    fn named_available(&self) -> bool {
        SecretStore::available(self)
    }
    fn named_get(&self, account: &str) -> Result<Option<String>, String> {
        guarded_account(account, |e| e.get_password())
    }
    fn named_set(&self, account: &str, value: &str) -> Result<(), String> {
        guarded_account(account, |e| e.set_password(value)).map(|_| ())
    }
    fn named_delete(&self, account: &str) -> Result<(), String> {
        guarded_account(account, |e| e.delete_credential()).map(|_| ())
    }
}

/// Credential-store account of a Service Account.
pub fn atlas_account(client_id: &str) -> String {
    format!("atlas-sa-{client_id}")
}

const ATLAS_FILE: &str = "atlas_secrets.json";
/// Sealed fallback file of the CSFLE credentials (one entry per connection).
const CSFLE_FILE: &str = "csfle_secrets.json";

pub(super) fn atlas_path(ctx: &VaultCtx) -> PathBuf {
    ctx.path.with_file_name(ATLAS_FILE)
}

pub(super) fn csfle_path(ctx: &VaultCtx) -> PathBuf {
    ctx.path.with_file_name(CSFLE_FILE)
}

/// `account -> vault-sealed secret` (tokens: `connection id -> ...`). A missing or unreadable file is an empty map.
fn read_named(path: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn write_named(path: &Path, map: &BTreeMap<String, String>) -> Result<(), AppError> {
    if map.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(AppError::io(e)),
            _ => Ok(()),
        };
    }
    let s = serde_json::to_string_pretty(map).map_err(|e| AppError::Serialize(e.to_string()))?;
    registry::write_atomic(path, s.as_bytes())
}

/// Where a saved named secret (Atlas client secret, CSFLE credentials) ended up.
#[derive(Debug, PartialEq)]
pub enum AtlasSecretOutcome {
    Keychain,
    Vault,
}

fn named_load(store: &dyn NamedSecretStore, ctx: &VaultCtx, file: &Path, account: &str) -> Option<String> {
    if store.named_available() {
        return store.named_get(account).ok().flatten();
    }
    let sealed = read_named(file).remove(account)?;
    ctx.session.with(|v| v.open(&sealed).ok()).flatten()
}

fn named_exists(store: &dyn NamedSecretStore, file: &Path, account: &str) -> bool {
    if store.named_available() {
        return store.named_get(account).ok().flatten().is_some();
    }
    read_named(file).contains_key(account)
}

/// `Vault("vault_locked" | "vault_uninitialized" | "vault_seal_failed")` when there is no credential
/// store and the vault cannot seal the value, `Vault("keychain_refused")` when the store refuses.
fn named_save(store: &dyn NamedSecretStore, ctx: &VaultCtx, file: &Path, account: &str, secret: &str) -> Result<AtlasSecretOutcome, AppError> {
    if store.named_available() {
        return store.named_set(account, secret).map(|_| AtlasSecretOutcome::Keychain).map_err(|_| AppError::Vault("keychain_refused".into()));
    }
    if !ctx.session.is_unlocked() {
        return Err(AppError::Vault(match vault::read_file(&ctx.path) {
            Ok(None) => "vault_uninitialized".into(),
            _ => "vault_locked".into(),
        }));
    }
    let Some(Ok(sealed)) = ctx.session.with(|v| v.seal(secret)) else {
        return Err(AppError::Vault("vault_seal_failed".into()));
    };
    let mut map = read_named(file);
    map.insert(account.to_string(), sealed);
    write_named(file, &map)?;
    Ok(AtlasSecretOutcome::Vault)
}

fn named_forget(store: &dyn NamedSecretStore, file: &Path, account: &str) {
    if store.named_available() {
        let _ = store.named_delete(account);
        return;
    }
    let mut map = read_named(file);
    if map.remove(account).is_some() {
        let _ = write_named(file, &map);
    }
}

/// The stored client secret, or `None` when absent / unreadable (locked vault).
pub fn atlas_secret_load(store: &dyn NamedSecretStore, ctx: &VaultCtx, client_id: &str) -> Option<String> {
    named_load(store, ctx, &atlas_path(ctx), &atlas_account(client_id))
}

/// Whether a secret is stored for `client_id` (a sealed one counts even while the vault is locked).
pub fn atlas_secret_exists(store: &dyn NamedSecretStore, ctx: &VaultCtx, client_id: &str) -> bool {
    named_exists(store, &atlas_path(ctx), &atlas_account(client_id))
}

/// Persists the client secret (see `named_save` for the refusal codes).
pub fn atlas_secret_save(store: &dyn NamedSecretStore, ctx: &VaultCtx, client_id: &str, secret: &str) -> Result<AtlasSecretOutcome, AppError> {
    named_save(store, ctx, &atlas_path(ctx), &atlas_account(client_id), secret)
}

/// Drops the stored secret (needs no unlocked vault).
pub fn atlas_secret_forget(store: &dyn NamedSecretStore, ctx: &VaultCtx, client_id: &str) {
    named_forget(store, &atlas_path(ctx), &atlas_account(client_id));
}

// ---- CSFLE (KMS credentials + local master key) ------------------------------------------------------

/// Credential-store account of connection `id`'s CSFLE secret (see `csfle::KmsSecrets`).
pub fn csfle_account(id: u32) -> String {
    format!("csfle-{id}")
}

/// The stored KMS credentials JSON, or `None` when absent / unreadable (locked vault).
pub fn csfle_secret_load(store: &dyn NamedSecretStore, ctx: &VaultCtx, id: u32) -> Option<String> {
    named_load(store, ctx, &csfle_path(ctx), &csfle_account(id))
}

pub fn csfle_secret_exists(store: &dyn NamedSecretStore, ctx: &VaultCtx, id: u32) -> bool {
    named_exists(store, &csfle_path(ctx), &csfle_account(id))
}

pub fn csfle_secret_save(store: &dyn NamedSecretStore, ctx: &VaultCtx, id: u32, json: &str) -> Result<AtlasSecretOutcome, AppError> {
    named_save(store, ctx, &csfle_path(ctx), &csfle_account(id), json)
}

/// Drops the stored credentials (the connection or its encryption setup was removed).
pub fn csfle_secret_forget(store: &dyn NamedSecretStore, ctx: &VaultCtx, id: u32) {
    named_forget(store, &csfle_path(ctx), &csfle_account(id));
}

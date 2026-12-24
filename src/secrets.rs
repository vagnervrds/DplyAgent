use anyhow::{Context, Result};
use keyring::Entry;

const SERVICE_NAME: &str = "dplyagent";

pub fn credential_key_for_server(alias: &str) -> String {
    format!("server:{alias}")
}

pub fn set_secret(key: &str, secret: &str) -> Result<()> {
    let entry = Entry::new(SERVICE_NAME, key).context("failed to access OS keyring entry")?;
    entry
        .set_password(secret)
        .context("failed to save credential in OS keyring")?;
    Ok(())
}

#[allow(dead_code)]
pub fn get_secret(key: &str) -> Result<Option<String>> {
    let entry = Entry::new(SERVICE_NAME, key).context("failed to access OS keyring entry")?;
    match entry.get_password() {
        Ok(secret) => Ok(Some(secret)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(err) => Err(err).context("failed to read credential from OS keyring"),
    }
}

pub fn delete_secret(key: &str) -> Result<()> {
    let entry = Entry::new(SERVICE_NAME, key).context("failed to access OS keyring entry")?;
    match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(err).context("failed to delete credential from OS keyring"),
    }
}

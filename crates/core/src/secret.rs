//! Secrets go in the password store of the system: the Keychain on macOS, the Credential
//! Manager on Windows, and KWallet or GNOME Keyring on Linux. Never in the database.

use anyhow::{Result, anyhow};
use keyring::{Entry, Error};

/// Windows keeps at most 2560 bytes in one entry, and tokens can be longer.
const PART: usize = 2000;

fn entry(name: &str, part: usize) -> Result<Entry> {
    // A test copy must not touch the real sign-in.
    let test = std::env::var_os("NOTIFIER_DATA_DIR").map(|d| format!(" ({})", d.to_string_lossy())).unwrap_or_default();
    Entry::new(&format!("Notifier{test}"), &format!("{name} {part}")).map_err(explain)
}

fn explain(e: Error) -> anyhow::Error {
    let hint = if cfg!(target_os = "linux") { "; Notifier needs KWallet or GNOME Keyring to be running" } else { "" };
    anyhow!("the system's password store is not available: {e}{hint}")
}

/// Can secrets be kept on this computer?
pub fn ready() -> Result<()> {
    match entry("check", 0)?.get_password() {
        Ok(_) | Err(Error::NoEntry) => Ok(()),
        Err(e) => Err(explain(e)),
    }
}

pub fn get(name: &str) -> Result<Option<String>> {
    let mut all = vec![];
    for part in 0.. {
        match entry(name, part)?.get_secret() {
            Ok(bytes) => {
                let last = bytes.len() < PART;
                all.extend(bytes);
                if last {
                    return Ok(String::from_utf8(all).ok());
                }
            }
            Err(Error::NoEntry) => return Ok(None),
            Err(e) => return Err(explain(e)),
        }
    }
    Ok(None)
}

pub fn set(name: &str, value: &str) -> Result<()> {
    let bytes = value.as_bytes();
    // The last part is shorter than the others, which marks the end.
    for part in 0..=bytes.len() / PART {
        let end = bytes.len().min((part + 1) * PART);
        entry(name, part)?.set_secret(&bytes[part * PART..end]).map_err(explain)?;
    }
    Ok(())
}

pub fn remove(name: &str) -> Result<()> {
    for part in 0.. {
        match entry(name, part)?.delete_credential() {
            Ok(()) => {}
            Err(Error::NoEntry) => break,
            Err(e) => return Err(explain(e)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a password store, which build machines do not have.
    #[test]
    #[ignore]
    fn keeps_long_secrets() {
        ready().unwrap();
        for length in [5, PART, PART * 2 + 7] {
            let value = "x".repeat(length);
            set("notifier-test", &value).unwrap();
            assert_eq!(get("notifier-test").unwrap(), Some(value));
        }
        remove("notifier-test").unwrap();
        assert_eq!(get("notifier-test").unwrap(), None);
    }
}

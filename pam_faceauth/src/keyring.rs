//! Unlock the login keyring after a face login, the way Windows Hello does:
//! the user's password is sealed in the TPM when they log in with it, and
//! released only to a face login on this machine, booted the usual way.
//!
//! Two module arguments (gdm-password only; see docs/DESIGN.md):
//!
//! * `seal`: placed after the password check (`@include common-auth`), so it
//!   only runs once the password was accepted. Seals PAM_AUTHTOK with
//!   `systemd-creds --with-key=tpm2`, bound to PCRs 7+8+9 (Secure Boot
//!   policy, GRUB commands, kernel and initrd). Always returns PAM_IGNORE.
//! * `keyring`: on the face line. After a match, unseals the password and
//!   sets PAM_AUTHTOK, so the next `pam_gnome_keyring.so` unlocks the keyring.
//!
//! The TPM refuses to unseal after a kernel or boot change, on another
//! machine, or from a USB boot: the login then works as before (keyring
//! prompt), and the next password login seals the new state. Every failure
//! here is silent and changes nothing about whether the login succeeds.
//!
//! Sealed files: `/var/lib/faceauth-keyring/<user>.cred`, root only. The
//! face daemon (user `faceauth`) cannot read them.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const DEFAULT_STORE: &str = "/var/lib/faceauth-keyring";
pub const DEFAULT_PCRS: &str = "7+8+9";
const ENROLLED_DIR: &str = "/var/lib/faceauth";
const SYSTEMD_CREDS: &str = "/usr/bin/systemd-creds";
const CRED_NAME: &str = "faceauth-keyring";
const TPM_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_SECRET: usize = 4096;

pub struct Options {
    pub store: PathBuf,
    pub pcrs: String,
}

impl Options {
    pub fn from_args(args: &[String]) -> Self {
        let mut o = Options { store: PathBuf::from(DEFAULT_STORE), pcrs: DEFAULT_PCRS.into() };
        for a in args {
            if let Some(v) = a.strip_prefix("store=") {
                if v.starts_with('/') {
                    o.store = PathBuf::from(v);
                }
            } else if let Some(v) = a.strip_prefix("pcrs=") {
                if !v.is_empty() && v.chars().all(|c| c.is_ascii_digit() || c == '+') {
                    o.pcrs = v.into();
                }
            }
        }
        o
    }

    fn file(&self, user: &str) -> Option<PathBuf> {
        safe_user(user).then(|| self.store.join(format!("{user}.cred")))
    }
}

/// Usernames that are safe as a file name (stricter than faceauth-core's check).
fn safe_user(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 64
        && !user.starts_with('.')
        && !user.starts_with('-')
        && user.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Has this user set up face unlock? (The daemon keeps a directory per user.)
pub fn face_enrolled(user: &str) -> bool {
    safe_user(user) && Path::new(ENROLLED_DIR).join(user).join("models.enc").exists()
}

/// Seal `secret` for `user`. Errors are for logging only.
pub fn seal(opts: &Options, user: &str, secret: &[u8]) -> Result<(), String> {
    if secret.is_empty() || secret.len() > MAX_SECRET {
        return Err("no usable password".into());
    }
    let file = opts.file(user).ok_or("unsafe user name")?;
    if !face_enrolled(user) {
        // Face unlock removed: don't keep a sealed password around for it.
        let _ = fs::remove_file(&file);
        return Err("face unlock not set up for this user".into());
    }
    ensure_store(&opts.store)?;
    let tmp = opts.store.join(format!(".{user}.cred.tmp"));
    let _ = fs::remove_file(&tmp);
    let out = run_creds(
        &[
            "encrypt",
            "--with-key=tpm2",
            &format!("--tpm2-pcrs={}", opts.pcrs),
            &format!("--name={CRED_NAME}"),
            "-",
            tmp.to_str().ok_or("bad path")?,
        ],
        secret,
    )?;
    drop(out);
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &file).map_err(|e| e.to_string())?;
    Ok(())
}

/// The sealed secret for `user`, if the TPM releases it.
pub fn unseal(opts: &Options, user: &str) -> Result<Vec<u8>, String> {
    let file = opts.file(user).ok_or("unsafe user name")?;
    let meta = fs::symlink_metadata(&file).map_err(|_| "nothing sealed yet")?;
    // Only trust a regular, root-owned, private file in a root-owned private dir.
    let dir = fs::symlink_metadata(&opts.store).map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
        return Err("sealed file has unsafe ownership or permissions".into());
    }
    if !dir.is_dir() || dir.uid() != 0 || dir.mode() & 0o077 != 0 {
        return Err("store directory has unsafe ownership or permissions".into());
    }
    run_creds(&["decrypt", &format!("--name={CRED_NAME}"), file.to_str().ok_or("bad path")?, "-"], &[])
}

fn ensure_store(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| e.to_string())?;
    }
    let m = fs::symlink_metadata(dir).map_err(|e| e.to_string())?;
    if !m.is_dir() || m.uid() != 0 {
        return Err("store directory is not a root-owned directory".into());
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())
}

/// Run systemd-creds with a clean environment, `input` on stdin; stdout back.
/// Killed after TPM_TIMEOUT so a stuck TPM can't hang the login screen.
fn run_creds(args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let mut child = Command::new(SYSTEMD_CREDS)
        .args(args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("SYSTEMD_LOG_LEVEL", "err")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("systemd-creds: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input).map_err(|e| e.to_string())?;
    }
    let start = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(s) => break s,
            None if start.elapsed() > TPM_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("systemd-creds timed out".into());
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let mut out = Vec::new();
    if let Some(mut s) = child.stdout.take() {
        let _ = s.by_ref().take(MAX_SECRET as u64 + 1).read_to_end(&mut out);
    }
    if !status.success() {
        let mut err = String::new();
        if let Some(mut s) = child.stderr.take() {
            let _ = s.by_ref().take(512).read_to_string(&mut err);
        }
        wipe(&mut out);
        return Err(format!("systemd-creds failed: {}", err.trim()));
    }
    if out.len() > MAX_SECRET {
        wipe(&mut out);
        return Err("unsealed secret too long".into());
    }
    Ok(out)
}

/// Overwrite a buffer that held the password.
pub fn wipe(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // volatile so the compiler can't drop the writes as dead stores
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_names_are_checked() {
        assert!(safe_user("ibrahim-butt"));
        assert!(safe_user("a.b_c"));
        for bad in ["", "..", ".hidden", "-rf", "a/b", "a b", "x\n", &"a".repeat(65)] {
            assert!(!safe_user(bad), "{bad:?}");
        }
    }

    #[test]
    fn options_ignore_unsafe_values() {
        let o = Options::from_args(&["store=relative".into(), "pcrs=7;rm".into()]);
        assert_eq!(o.store, PathBuf::from(DEFAULT_STORE));
        assert_eq!(o.pcrs, DEFAULT_PCRS);
        let o = Options::from_args(&["store=/tmp/x".into(), "pcrs=7".into()]);
        assert_eq!(o.store, PathBuf::from("/tmp/x"));
        assert_eq!(o.pcrs, "7");
    }
}

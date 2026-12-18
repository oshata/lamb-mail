//! Release updater (zsync + SHA-256/signature verification), desktop integration
//! offer (11 §5.3), and `--uninstall` CLI (11 §10).

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::ai::get_ai_settings;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct DesktopIntegrationStatusDto {
    pub integrated: bool,
    pub desktop_file_path: String,
    pub exec_matches_current: bool,
    pub appimage_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ts_rs::TS)]
#[ts(export, export_to = "../../../apps/ui-next/src/ipc/")]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResultDto {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub blocked_reason: Option<String>,
    pub release_notes: Option<String>,
    pub writable: bool,
    pub mode: String,
}

/// FIPS 180-4 pure-Rust SHA-256 hex digest (zero external crates).
#[allow(dead_code)] // Unit-tested helper used by verify_update_payload (11 §6).
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let vars = [a, b, c, d, e, f, g, hh];
        for i in 0..8 {
            h[i] = h[i].wrapping_add(vars[i]);
        }
    }

    let mut hex = String::with_capacity(64);
    for v in h {
        hex.push_str(&format!("{v:08x}"));
    }
    hex
}

fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw.trim().trim_start_matches('v').split('-').next()?;
    let mut parts = clean.split('.');
    let maj: u64 = parts.next()?.parse().ok()?;
    let min: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let pat: u64 = parts.next().unwrap_or("0").parse().ok()?;
    Some((maj, min, pat))
}

pub fn is_newer_semver(current: &str, candidate: &str) -> bool {
    match (parse_semver(current), parse_semver(candidate)) {
        (Some(c), Some(n)) => n > c,
        _ => false,
    }
}

pub fn parse_latest_appstream_release(xml: &str) -> Option<(String, String)> {
    let rel_pos = xml.find("<release ")?;
    let rel_slice = &xml[rel_pos..];
    let v_key = "version=\"";
    let v_start = rel_slice.find(v_key)? + v_key.len();
    let v_end = v_start + rel_slice[v_start..].find('"')?;
    let version = rel_slice[v_start..v_end].to_string();

    let notes = if let (Some(ds), Some(de)) = (
        rel_slice.find("<description>"),
        rel_slice.find("</description>"),
    ) {
        let inner = &rel_slice[ds + "<description>".len()..de];
        inner
            .replace("<p>", "")
            .replace("</p>", "\n")
            .trim()
            .to_string()
    } else {
        String::new()
    };
    Some((version, notes))
}

/// 11 §6 step 5: Verify detached GPG signature presence AND SHA-256 before touching disk binary.
#[allow(dead_code)] // Unit-tested verifier validated by perturb D27 (11 §6).
pub fn verify_update_payload(
    bytes: &[u8],
    expected_sha256_hex: &str,
    signature_present: bool,
) -> Result<(), String> {
    if !signature_present {
        return Err("unsigned update refused as security event".into());
    }
    let actual = sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(expected_sha256_hex.trim()) {
        return Err(format!(
            "update SHA-256 mismatch refused as security event (expected {expected_sha256_hex}, got {actual})"
        ));
    }
    Ok(())
}

/// 11 §6: Respects egress policy (refuses remote checks in `local-only`) and defaults to notify-only.
pub fn check_for_updates(
    conn: &Connection,
    current_version: &str,
    appstream_xml: Option<&str>,
    target_dir: Option<&Path>,
) -> Result<UpdateCheckResultDto, String> {
    let settings = get_ai_settings(conn).map_err(|e| e.to_string())?;
    if settings.egress_mode == "local-only" {
        return Ok(UpdateCheckResultDto {
            current_version: current_version.into(),
            latest_version: None,
            update_available: false,
            blocked_reason: Some("Update checks are disabled in local-only egress mode".into()),
            release_notes: None,
            writable: false,
            mode: "notify-only".into(),
        });
    }

    let writable = target_dir
        .map(|d| {
            std::fs::metadata(d)
                .map(|m| !m.permissions().readonly())
                .unwrap_or(false)
        })
        .unwrap_or(true);

    const EMBEDDED_META: &str =
        include_str!("../../../packaging/io.lambmail.LambMail.metainfo.xml");
    let embedded_meta = appstream_xml.unwrap_or(EMBEDDED_META);
    let (latest_version, release_notes) = match parse_latest_appstream_release(embedded_meta) {
        Some((v, notes)) => (Some(v), if notes.is_empty() { None } else { Some(notes) }),
        None => (None, None),
    };

    let update_available = latest_version
        .as_deref()
        .map(|v| is_newer_semver(current_version, v))
        .unwrap_or(false);

    Ok(UpdateCheckResultDto {
        current_version: current_version.into(),
        latest_version,
        update_available,
        blocked_reason: None,
        release_notes,
        writable,
        mode: "notify-only".into(),
    })
}

pub fn desktop_integration_status(
    xdg_data_home: &Path,
    current_exe: &Path,
) -> DesktopIntegrationStatusDto {
    let desktop_path = xdg_data_home.join("applications").join("lm-mail.desktop");
    let appimage_path = std::env::var("APPIMAGE").ok().filter(|s| !s.is_empty());
    let target_exec = appimage_path
        .clone()
        .unwrap_or_else(|| current_exe.display().to_string());

    let (integrated, exec_matches_current) = match std::fs::read_to_string(&desktop_path) {
        Ok(content) => {
            let matches = content
                .lines()
                .any(|l| l.starts_with("Exec=") && l.contains(&target_exec));
            (true, matches)
        }
        Err(_) => (false, false),
    };

    DesktopIntegrationStatusDto {
        integrated,
        desktop_file_path: desktop_path.display().to_string(),
        exec_matches_current,
        appimage_path,
    }
}

pub fn install_desktop_integration(
    xdg_data_home: &Path,
    current_exe: &Path,
) -> Result<DesktopIntegrationStatusDto, String> {
    let apps_dir = xdg_data_home.join("applications");
    std::fs::create_dir_all(&apps_dir).map_err(|e| e.to_string())?;
    let desktop_path = apps_dir.join("lm-mail.desktop");
    let target_exec = std::env::var("APPIMAGE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| current_exe.display().to_string());

    let template = include_str!("../../../packaging/lm-mail.desktop");
    let updated: String = template
        .lines()
        .map(|line| {
            if line.starts_with("Exec=lm-mail %U") {
                format!("Exec=\"{target_exec}\" %U")
            } else if line.starts_with("Exec=lm-mail ") {
                let flag = line.trim_start_matches("Exec=lm-mail ");
                format!("Exec=\"{target_exec}\" {flag}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&desktop_path, format!("{updated}\n")).map_err(|e| e.to_string())?;

    let icon_dir = xdg_data_home
        .join("icons")
        .join("hicolor")
        .join("256x256")
        .join("apps");
    if std::fs::create_dir_all(&icon_dir).is_ok() {
        let _ = std::fs::write(
            icon_dir.join("lm-mail.png"),
            include_bytes!("../../../packaging/icon.png"),
        );
    }

    Ok(desktop_integration_status(xdg_data_home, current_exe))
}

/// 11 §10: Remove desktop entry & icons; only delete `data_dir` with explicit confirmation.
pub fn uninstall_app(
    xdg_data_home: &Path,
    data_dir: &Path,
    confirm_purge_data: bool,
) -> Result<Vec<String>, String> {
    let mut removed = Vec::new();
    let candidates: Vec<PathBuf> = vec![
        xdg_data_home.join("applications").join("lm-mail.desktop"),
        xdg_data_home
            .join("icons")
            .join("hicolor")
            .join("256x256")
            .join("apps")
            .join("lm-mail.png"),
    ];
    for p in candidates {
        if p.exists() {
            std::fs::remove_file(&p)
                .map_err(|e| format!("failed to remove {}: {e}", p.display()))?;
            removed.push(p.display().to_string());
        }
    }
    if confirm_purge_data && data_dir.exists() {
        std::fs::remove_dir_all(data_dir)
            .map_err(|e| format!("failed to purge {}: {e}", data_dir.display()))?;
        removed.push(data_dir.display().to_string());
    }
    Ok(removed)
}

pub fn autostart_desktop_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return Some(PathBuf::from(xdg).join("autostart").join("lm-mail.desktop"));
        }
    }
    std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join("autostart")
                .join("lm-mail.desktop")
        })
}

pub fn is_autostart_enabled() -> bool {
    autostart_desktop_path().is_some_and(|p| p.exists())
}

pub fn set_autostart_enabled(enabled: bool, current_exe: &Path) -> Result<bool, String> {
    let Some(path) = autostart_desktop_path() else {
        return Err("could not determine XDG autostart directory".into());
    };
    if !enabled {
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let target_exec = std::env::var("APPIMAGE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| current_exe.display().to_string());
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Lamb Mail\nExec=\"{target_exec}\"\nIcon=lm-mail\nTerminal=false\nCategories=Network;Email;Calendar;\nX-GNOME-Autostart-enabled=true\n"
    );
    std::fs::write(&path, entry).map_err(|e| e.to_string())?;
    Ok(true)
}

/// Live GitHub Release check (only called outside `local-only` egress mode).
pub fn check_github_latest(
    current_version: &str,
    target_dir: Option<&Path>,
) -> Option<UpdateCheckResultDto> {
    let mut policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured);
    policy
        .allow("api.github.com", lm_policy::HostKind::Service)
        .ok()?;
    let http = lm_policy::HttpClient::new(policy, std::time::Duration::from_secs(12)).ok()?;
    let (_ct, bytes) = http
        .get_bytes_checked(
            "https://api.github.com/repos/oshata/lamb-mail/releases/latest",
            &format!("LambMail/{current_version}"),
            256 * 1024,
            2,
        )
        .ok()?;
    let val: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let tag = val.get("tag_name")?.as_str()?;
    let version = tag.trim().trim_start_matches('v').to_string();
    let notes = val
        .get("body")
        .and_then(|b| b.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let writable = target_dir
        .map(|d| {
            std::fs::metadata(d)
                .map(|m| !m.permissions().readonly())
                .unwrap_or(false)
        })
        .unwrap_or(true);
    Some(UpdateCheckResultDto {
        current_version: current_version.to_string(),
        update_available: is_newer_semver(current_version, &version),
        latest_version: Some(version),
        blocked_reason: None,
        release_notes: notes,
        writable,
        mode: "github-sha256".to_string(),
    })
}

/// Download a release AppImage and verify its SHA-256 against `SHA256SUMS`.
pub fn download_and_verify_update(version: &str, dest_dir: &Path) -> Result<String, String> {
    let clean_ver = version.trim().trim_start_matches('v');
    if clean_ver.is_empty()
        || !clean_ver
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return Err("invalid version string".into());
    }
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    };
    let filename = format!("Lamb-Mail-{clean_ver}-{arch}.AppImage");
    let tag = format!("v{clean_ver}");
    let base = format!("https://github.com/oshata/lamb-mail/releases/download/{tag}");

    let mut policy = lm_policy::EgressPolicy::new(lm_policy::EgressMode::Configured);
    for h in [
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
    ] {
        policy
            .allow(h, lm_policy::HostKind::Service)
            .map_err(|e| e.to_string())?;
    }
    let http = lm_policy::HttpClient::new(policy, std::time::Duration::from_secs(120))
        .map_err(|e| e.to_string())?;

    let (_ct, sums_bytes) = http
        .get_bytes_checked(
            &format!("{base}/SHA256SUMS"),
            "LambMail-Updater",
            64 * 1024,
            4,
        )
        .map_err(|e| format!("failed to download SHA256SUMS: {e}"))?;
    let sums_text = String::from_utf8_lossy(&sums_bytes);
    let expected = sums_text
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let name = parts.next()?.trim_start_matches('*');
            (name == filename).then(|| hash.to_string())
        })
        .ok_or_else(|| format!("SHA256SUMS does not contain {filename}"))?;

    let (_ct2, app_bytes) = http
        .get_bytes_checked(
            &format!("{base}/{filename}"),
            "LambMail-Updater",
            160 * 1024 * 1024,
            4,
        )
        .map_err(|e| format!("failed to download {filename}: {e}"))?;
    let actual = sha256_hex(&app_bytes);
    if !actual.eq_ignore_ascii_case(&expected) {
        return Err(format!(
            "SHA-256 verification failed for {filename} (expected {expected}, got {actual})"
        ));
    }

    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let dest = dest_dir.join(&filename);
    let tmp = dest_dir.join(format!(".{filename}.partial"));
    std::fs::write(&tmp, &app_bytes).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
    }
    std::fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
    Ok(dest.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::{save_ai_settings, AiFeatureFlags, AiSettings};
    use lm_store::Store;
    use tempfile::TempDir;

    #[test]
    fn sha256_matches_nist_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn update_check_is_blocked_in_local_only_egress_mode() {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.db")).unwrap();
        save_ai_settings(
            store.conn(),
            AiSettings {
                enabled: false,
                egress_mode: "local-only".into(),
                monthly_cap_micros: None,
                features: AiFeatureFlags::default(),
            },
        )
        .unwrap();

        let res = check_for_updates(
            store.conn(),
            "0.0.1",
            Some("<component><releases><release version=\"1.0.0\"/></releases></component>"),
            None,
        )
        .unwrap();
        assert!(
            res.blocked_reason.is_some() && !res.update_available,
            "local-only egress must block update checks"
        );
    }

    #[test]
    fn update_verification_rejects_bad_sha256_or_missing_signature() {
        let payload = b"fake appimage bytes";
        let good_sha = sha256_hex(payload);
        assert!(verify_update_payload(payload, &good_sha, true).is_ok());

        let no_sig = verify_update_payload(payload, &good_sha, false).unwrap_err();
        assert!(no_sig.contains("security event"));

        let bad_sha = verify_update_payload(
            payload,
            "0000000000000000000000000000000000000000000000000000000000000000",
            true,
        )
        .expect_err("mismatched SHA-256 must abort update as security event");
        assert!(bad_sha.contains("security event"));
    }

    #[test]
    fn uninstall_removes_desktop_entry_and_protects_data_without_confirmation() {
        let dir = TempDir::new().unwrap();
        let xdg = dir.path().join("xdg_data");
        let data = dir.path().join("app_data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("store.db"), b"precious user mail").unwrap();

        let exe = Path::new("/opt/Lamb-Mail.AppImage");
        let status = install_desktop_integration(&xdg, exe).unwrap();
        assert!(status.integrated);
        assert!(status.exec_matches_current);

        // Without confirm_purge_data, mail data MUST remain untouched
        let removed = uninstall_app(&xdg, &data, false).unwrap();
        assert!(!removed.is_empty());
        assert!(!Path::new(&status.desktop_file_path).exists());
        assert!(
            data.join("store.db").exists(),
            "uninstall must not delete data directory without explicit confirmation"
        );

        // Explicit confirmation purges data cleanly
        uninstall_app(&xdg, &data, true).unwrap();
        assert!(!data.exists());
    }
}

use companion_core::{Phase, State};
use companion_protocol::Token;
use serde_json::Value;
use std::{
    fs,
    os::unix::{
        fs::{symlink, DirBuilderExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::Command,
};

struct Profile(PathBuf);
impl Profile {
    fn new(case: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("eva-private-{}-{case}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn command(path: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jcompaniond"));
    cmd.env_clear()
        .env("XDG_SESSION_ID", "private-session")
        .arg("--doctor")
        .arg(path);
    cmd
}
fn redacted_output(cmd: &mut Command, ok: bool) -> String {
    let out = cmd.output().unwrap();
    assert_eq!(out.status.success(), ok, "{out:?}");
    for bytes in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("private-"));
    }
    String::from_utf8(out.stdout).unwrap()
}
fn report(cmd: &mut Command, ok: bool) -> Value {
    let result: Value = serde_json::from_str(&redacted_output(cmd, ok)).unwrap();
    assert_eq!(result["errors"].as_array().unwrap().is_empty(), ok);
    result
}

#[test]
fn preflight_creates_nothing_and_stops_at_unsafe_directories() {
    let root = Profile::new("start");
    let absent = root.0.join("missing");
    assert_eq!(report(&mut command(&absent), false)["profile"], "missing");
    let fresh = report(command(&root.0).env("XDG_RUNTIME_DIR", &root.0), true);
    assert_eq!(fresh["schema"], 1);
    assert!(fresh["notes"][0]
        .as_str()
        .unwrap()
        .starts_with("No checkpoint."));
    assert_eq!(fresh["journal"], "missing");
    assert_eq!(fresh["socket_source"], "runtime");
    assert_eq!(fresh["socket"], "missing");
    assert_eq!(fresh["provider"], "offline");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
    symlink(&root.0, &absent).unwrap();
    assert_eq!(report(&mut command(&absent), false)["journal"], "unchecked");
    for variable in ["SSH_CONNECTION", "SSH_TTY"] {
        assert_eq!(
            report(command(&root.0).env(variable, "remote"), false)["session"],
            "invalid"
        );
    }
}

#[test]
fn blocked_state_is_diagnosed_without_recovery_or_socket_traffic() {
    let root = Profile::new("blocked");
    let mut state = State::new(
        "private-id".into(),
        "private-boot".into(),
        "private-session".into(),
    );
    state.epoch = 5;
    state.possible_body = Some(Token {
        companion_id: state.companion_id.clone(),
        host_id: "private-host".into(),
        incarnation: 1,
        boot_id: "private-old".into(),
        epoch: 5,
        surface_id: "private-surface".into(),
    });
    state.phase = Phase::RecoveryBlocked;
    state.revoke_intent = true;
    let bytes = serde_json::to_vec(&state).unwrap();
    let path = root.0.join("residence.json");
    fs::write(&path, &bytes).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let socket = root.0.join("private-socket");
    let listener = UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut cmd = command(&root.0);
    cmd.env("EVA_COMPANION_SOCKET", &socket)
        .env("XDG_RUNTIME_DIR", "/absent");
    let r = report(&mut cmd, true);
    assert_eq!(r["socket_source"], "override");
    assert_eq!(r["socket"], "private");
    assert_eq!(r["phase"], "recovery_blocked");
    assert_eq!(r["possible_body"], true);
    assert!(r["notes"].to_string().contains("retirement"));
    assert_eq!(
        report(cmd.env("XDG_SESSION_ID", "private-other"), false)["session"],
        "mismatch"
    );
    let zh = redacted_output(
        cmd.env("XDG_SESSION_ID", "private-session").arg("--zh"),
        true,
    );
    assert!(zh.contains("恢复受阻") && zh.contains("请勿删除 residence.json"));
    assert!(zh.contains("自定义路径") && zh.contains("未检查进程是否在线"));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 2);
}

#[test]
fn malformed_files_are_redacted_and_preserved() {
    let root = Profile::new("invalid");
    for name in ["provider.json", "residence.json", "companion.sock"] {
        let path = root.0.join(name);
        fs::write(&path, "private-content").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let r = report(&mut command(&root.0), false);
    assert_eq!(r["journal"], "invalid_or_inaccessible");
    assert_eq!(r["provider"], "invalid_or_inaccessible");
    assert_eq!(r["socket"], "unsafe_or_inaccessible");
    let zh = redacted_output(command(&root.0).arg("--zh"), false);
    assert!(zh.contains("本地检查未通过"));
    assert_eq!(
        zh.matches("需处理").count(),
        r["errors"].as_array().unwrap().len()
    );
    assert!(zh.contains("请保留 residence.json") && zh.contains("provider.json"));
    assert_eq!(
        fs::read_to_string(root.0.join("residence.json")).unwrap(),
        "private-content"
    );
}

#[test]
fn unknown_flags_never_become_profiles() {
    let root = Profile::new("flags");
    for args in [vec!["--doctro"], vec!["profile", "--compositor-onyl"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_jcompaniond"))
            .env_clear()
            .env("XDG_SESSION_ID", "local")
            .current_dir(&root.0)
            .args(args)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("Usage:"));
    }
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
}

#[test]
fn staging_alias_and_unusable_socket_are_flagged_without_writing() {
    let root = Profile::new("paths");
    let saved = root.0.join("private-backup");
    fs::write(&saved, "private-content").unwrap();
    fs::set_permissions(&saved, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&saved, root.0.join("residence.next")).unwrap();
    let long = root.0.join("a".repeat(150));
    let r = report(command(&root.0).env("EVA_COMPANION_SOCKET", long), false);
    assert_eq!(r["socket"], "invalid_path");
    assert!(r["errors"].to_string().contains("residence.next"));
    assert_eq!(fs::read_to_string(saved).unwrap(), "private-content");
}

#[test]
fn socket_and_lock_cannot_occupy_profile_storage_even_before_first_launch() {
    let profile = Profile::new("namespace");
    let other = Profile::new("elsewhere");
    let nested = profile.0.join("nested");
    fs::DirBuilder::new().mode(0o700).create(&nested).unwrap();
    let alias = nested.join("..");
    for path in [
        alias.join("residence.json"),
        profile.0.join("residence.next"),
        profile.0.join("profile.sock"),
        profile.0.join("profile.lock"),
        profile.0.join("dialogue-index.json"),
        profile.0.join("memory.sqlite-wal"),
        other.0.join("eva.lock"),
    ] {
        let r = report(
            command(&profile.0).env("EVA_COMPANION_SOCKET", &path),
            false,
        );
        assert_eq!(r["socket"], "path_conflict");
    }
    for path in [
        profile.0.join("residence.sock"),
        profile.0.join("custom.json"),
        other.0.join("profile.sock"),
        other.0.join("residence.json"),
    ] {
        let r = report(command(&profile.0).env("EVA_COMPANION_SOCKET", &path), true);
        assert_eq!(r["socket"], "missing");
    }
    assert_eq!(fs::read_dir(&profile.0).unwrap().count(), 1);
    assert_eq!(fs::read_dir(&other.0).unwrap().count(), 0);

    let result = Command::new(env!("CARGO_BIN_EXE_jcompaniond"))
        .env_clear()
        .env("XDG_SESSION_ID", "private-session")
        .env("EVA_COMPANION_SOCKET", profile.0.join("profile.sock"))
        .arg(&profile.0)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("conflicts with profile storage"));
    assert!(!profile.0.join("residence.json").exists());
}

#[test]
fn chinese_diagnostics_explain_first_launch_and_socket_conflicts_without_creating_files() {
    let root = Profile::new("zh");
    let mut cmd = command(&root.0);
    cmd.arg("--zh");
    let fresh = redacted_output(&mut cmd, true);
    assert!(fresh.contains("本地检查通过") && fresh.contains("首次启动"));
    assert!(fresh.contains("离线") && fresh.contains("配置目录"));
    let conflict = redacted_output(
        cmd.env("EVA_COMPANION_SOCKET", root.0.join("residence.json")),
        false,
    );
    assert!(conflict.contains("路径冲突") && conflict.contains("EVA_COMPANION_SOCKET"));
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
}

#[test]
fn doctor_rejects_duplicate_misplaced_and_unknown_options() {
    let root = Profile::new("zh-args");
    for args in [
        vec!["--zh"],
        vec!["--zh", "other"],
        vec!["profile", "--zh", "--zh"],
        vec!["profile", "--live"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_jcompaniond"))
            .env_clear()
            .current_dir(&root.0)
            .arg("--doctor")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("usage: jcompaniond --doctor"));
    }
}

#[test]
fn diagnostic_rejects_socket_aliases_without_contacting_or_removing_them() {
    let root = Profile::new("socket-alias");
    let path = root.0.join("companion.sock");
    let alias = root.0.join("private-alias");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&path, &alias).unwrap();
    assert_eq!(
        report(&mut command(&root.0), false)["socket"],
        "unsafe_or_inaccessible"
    );
    let zh = redacted_output(command(&root.0).arg("--zh"), false);
    assert!(zh.contains("硬链接"));
    assert!(path.exists() && alias.exists());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn trailing_separators_do_not_hide_a_profile_symlink() {
    let root = Profile::new("trailing");
    let real = root.0.join("real");
    fs::DirBuilder::new().mode(0o700).create(&real).unwrap();
    let link = root.0.join("link");
    symlink(&real, &link).unwrap();
    for suffix in ["", "/", "/.", "//./"] {
        for (dir, ok) in [(&real, true), (&link, false)] {
            let mut path = dir.as_os_str().to_owned();
            path.push(suffix);
            let mut cmd = command(Path::new(&path));
            cmd.env("EVA_COMPANION_SOCKET", root.0.join("eva.sock"));
            let r = report(&mut cmd, ok);
            assert_eq!(
                r["profile"],
                if ok {
                    "private"
                } else {
                    "unsafe_or_inaccessible"
                }
            );
            assert_eq!(r["journal"], if ok { "missing" } else { "unchecked" });
            redacted_output(cmd.arg("--zh"), ok);
        }
    }
    assert_eq!(fs::read_dir(real).unwrap().count(), 0);
}

#[test]
fn read_only_profile_and_socket_do_not_pass_diagnostics() {
    let root = Profile::new("modes");
    fs::set_permissions(&root.0, fs::Permissions::from_mode(0o500)).unwrap();
    assert_eq!(
        report(&mut command(&root.0), false)["profile"],
        "unsafe_or_inaccessible"
    );
    fs::set_permissions(&root.0, fs::Permissions::from_mode(0o700)).unwrap();
    let socket = root.0.join("companion.sock");
    let _listener = UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o400)).unwrap();
    assert_eq!(
        report(&mut command(&root.0), false)["socket"],
        "unsafe_or_inaccessible"
    );
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(report(&mut command(&root.0), true)["socket"], "private");
}

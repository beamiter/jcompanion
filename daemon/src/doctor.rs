//! A snapshot of local prerequisites. Never create a profile, acquire its
//! lock, connect to a peer, resolve credentials or initiate recovery.
use crate::{local_session, read_provider_config, socket_path, storage, SocketSource, Store};
use companion_core::Phase;
use companion_protocol::Presence;
use serde::Serialize;
use std::{ffi::OsString, fs, io, os::unix::fs::MetadataExt, path::Path};

// Only the original field value is serialized. The Chinese view consumes
// the same findings without translating arbitrary strings from a profile.
#[derive(Serialize)]
#[serde(transparent)]
struct Text {
    json: &'static str,
    #[serde(skip)]
    zh: &'static str,
}

const fn text(json: &'static str, zh: &'static str) -> Text {
    Text { json, zh }
}

const UNCHECKED: Text = text("unchecked", "未检查");
const NO_SOCKET: Text = text("missing", "未找到");

#[derive(Serialize)]
struct Report {
    schema: u8,
    socket_source: SocketSource,
    session: Text,
    profile: Text,
    journal: Text,
    phase: Option<Phase>,
    possible_body: Option<bool>,
    socket: Text,
    provider: Text,
    errors: Vec<Text>,
    notes: Vec<Text>,
}

impl Report {
    fn print_zh(&self) {
        let source = match self.socket_source {
            SocketSource::Override => "自定义路径",
            SocketSource::Runtime => "运行时目录",
            SocketSource::Profile => "配置目录",
        };
        let summary = if self.errors.is_empty() {
            "本地检查通过"
        } else {
            "本地检查未通过"
        };
        println!("Eva 只读诊断 · {summary}");
        println!("图形会话　{}", self.session.zh);
        println!("配置目录　{}", self.profile.zh);
        println!("状态记录　{}", self.journal.zh);
        if let Some(phase) = &self.phase {
            let phase = match phase {
                Phase::Unplaced => "尚未分配窗口",
                Phase::Preparing => "正在准备切换窗口",
                Phase::AwaitingRemovalProof => "等待原窗口确认移除角色",
                Phase::Granted => "已授权窗口展示角色",
                Phase::Active => "窗口已确认展示角色",
                Phase::RecoveryBlocked => "恢复受阻",
                Phase::Suppressed => "暂不展示角色",
            };
            println!("上次状态　{phase}");
        }
        if self.possible_body == Some(true) {
            println!("根据上次记录，可能仍有窗口在展示 Eva。");
        }
        println!("套接字　　{}（{source}）", self.socket.zh);
        println!("模型服务　{}", self.provider.zh);
        for error in &self.errors {
            println!("需处理　{}", error.zh);
        }
        for note in &self.notes {
            println!("提示　　{}", note.zh);
        }
    }
}

// Optional stores can disable individual features without preventing startup.
// Match their loaders' file checks without opening journals or SQLite.
fn check_optional_stores(dir: &Path, notes: &mut Vec<Text>) {
    let invalid = |name: &str, private: bool| match fs::symlink_metadata(dir.join(name)) {
        Ok(m) => {
            !m.is_file()
                || (private && (m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o077 != 0))
        }
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    };
    // Only literal filenames can appear in diagnostic output.
    macro_rules! store {
        (private, $name:literal, $feature:literal) => {
            if invalid($name, true) {
                notes.push(text(
                    concat!("Check ", $name, ". Expect an owned private regular file."),
                    concat!(
                        $feature,
                        "可能不可用。请确认 ",
                        $name,
                        " 为当前用户的普通文件，权限建议为 0600。"
                    ),
                ));
            }
        };
        (regular, $name:literal, $feature:literal) => {
            if invalid($name, false) {
                notes.push(text(
                    concat!("Check ", $name, ". Expect a regular file."),
                    concat!(
                        "请确认",
                        $feature,
                        " ",
                        $name,
                        " 是普通文件，不能使用符号链接。"
                    ),
                ));
            }
        };
    }
    store!(private, "memory.sqlite", "记忆功能");
    store!(private, "dialogue-index.json", "对话索引");
    store!(private, "dialogue-events.json", "对话记录");
    store!(private, "usage-ledger.json", "用量记录");
    store!(private, "provider-preferences.json", "模型服务偏好设置");
    store!(private, "operations.json", "操作记录");
    store!(regular, "goals.json", "目标记录");
    store!(regular, "task-authority.json", "任务授权记录");
    store!(regular, "plans.json", "计划记录");
    store!(regular, "plans-handoff.json", "计划交接记录");
}

fn inspect(dir: &Path) -> Report {
    let session = local_session().ok();
    let (socket, source) = socket_path(dir);
    let mut report = Report {
        schema: 1,
        socket_source: source,
        session: text("local", "本地会话"),
        profile: text("private", "私有目录"),
        journal: UNCHECKED,
        phase: None,
        possible_body: None,
        socket: UNCHECKED,
        provider: UNCHECKED,
        errors: Vec::new(),
        notes: Vec::new(),
    };
    if session.is_none() {
        report.session = text("invalid", "无效或非本地会话");
        report.errors.push(text(
            "Run in the selected local graphical session with XDG_SESSION_ID set.",
            "请在运行 Eva 的本地图形会话中检查，确认已设置 XDG_SESSION_ID。",
        ));
    }
    if let Err(e) = storage::check_private_dir(dir) {
        report.profile = if e.kind() == io::ErrorKind::NotFound {
            text("missing", "未找到")
        } else {
            text("unsafe_or_inaccessible", "权限不符合要求或无法访问")
        };
        report.errors.push(text(
            "Check the profile path, ownership and 0700 permissions. Avoid symlinks.",
            "请核对配置目录路径，确保目录属于当前用户、权限为 0700，且不是符号链接。",
        ));
        return report;
    }
    if storage::check_lock_path(&dir.join("profile.lock")).is_err() {
        report.errors.push(text(
            "Check profile.lock. Use an owned 0600 regular file without aliases.",
            "请检查配置目录中的 profile.lock。应为当前用户的普通文件，权限为 0600，不能是符号链接或有其他硬链接。",
        ));
    }
    // A normal checkpoint may be moving into place while we inspect it.
    match fs::symlink_metadata(dir.join("residence.next")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Ok(m) if storage::private_regular_file(&m) => {}
        _ => report.errors.push(text(
            "Check residence.next. Staging requires an owned 0600 regular file with no other links.",
            "请检查 residence.next。它应是当前用户的普通文件，权限为 0600，且没有其他硬链接。",
        )),
    }
    match Store::read_journal(dir) {
        Err(_) => {
            report.journal = text("invalid_or_inaccessible", "无效或无法读取");
            report.errors.push(text(
                "Preserve residence.json. Check its ownership, 0600 permissions and recovery instructions.",
                "请保留 residence.json，核对所有者和 0600 权限，并参阅 docs/recovery.md。",
            ));
        }
        Ok(None) => {
            report.journal = text("missing", "未找到");
            report.notes.push(text(
                "No checkpoint. This is expected only before the first successful start.",
                "首次启动成功前可以没有状态记录。若曾使用 Eva，请核对配置目录。",
            ));
        }
        Ok(Some(state)) => {
            report.journal = text("valid", "有效");
            if session.is_some_and(|id| id != state.session_id) {
                report.session = text("mismatch", "与配置绑定的会话不一致");
                report.errors.push(text(
                    "Use the bound session or trusted desktop migration. See docs/recovery.md.",
                    "请回到原会话，或按 docs/recovery.md 通过受信桌面迁移。",
                ));
            }
            if state.phase == Phase::RecoveryBlocked || state.revoke_intent {
                report.notes.push(text(
                    "Awaiting retirement evidence. Reconnect the original host. Never delete the checkpoint to force a grant.",
                    "请让原终端重新连接并确认已移除角色。请勿删除 residence.json 强制恢复。",
                ));
            }
            if state.locked || state.mode == Presence::Hidden {
                report.notes.push(text(
                    "Presence is suppressed by lock or hidden mode.",
                    "请检查桌面锁定和角色隐藏设置。",
                ));
            }
            if state.desktop_observed && !state.desktop_known {
                report.notes.push(text(
                    "Waiting for the trusted desktop observer.",
                    "正在等待受信桌面报告当前状态。",
                ));
            }
            if state.compositor_only {
                report.notes.push(text(
                    "Compositor-only mode keeps native hosts anchor-only.",
                    "仅合成器模式下，终端只提供定位信息，由合成器绘制 Eva。",
                ));
            }
            report.phase = Some(state.phase);
            report.possible_body = Some(state.possible_body.is_some());
        }
    }
    check_optional_stores(dir, &mut report.notes);
    report.provider = match read_provider_config(dir) {
        Err("provider_absent") => text("offline", "离线（未配置）"),
        Ok(config) if config.validate().is_ok() => {
            if config.enabled {
                text("configured", "已配置，未验证凭据和连接")
            } else {
                text("disabled", "已停用")
            }
        }
        _ => {
            report.errors.push(text(
                "Check provider.json permissions and configuration. Credentials were not accessed.",
                "请核对 provider.json 的文件权限和配置内容。本次未读取凭据。",
            ));
            text("invalid_or_inaccessible", "配置无效或无法读取")
        }
    };
    if std::os::unix::net::SocketAddr::from_pathname(&socket).is_err() {
        report.socket = text("invalid_path", "路径无效");
        report.errors.push(text(
            "Choose a shorter Unix socket path in a private directory.",
            "请在私有目录中为套接字选择更短的路径。",
        ));
        return report;
    }
    let parent = socket.parent().unwrap_or(Path::new(""));
    report.socket = match storage::check_private_dir(parent) {
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && report.socket_source == SocketSource::Runtime
                && parent.parent().is_some_and(Path::is_dir) =>
        {
            NO_SOCKET
        }
        Err(_) => {
            report.errors.push(text(
                "Check the selected socket directory, ownership and 0700 permissions.",
                "请检查套接字所在目录是否属于当前用户，权限是否为 0700。",
            ));
            text("invalid_parent", "所在目录无效")
        }
        Ok(()) if storage::check_socket_namespace(dir, &socket).is_err() => {
            report
                .errors
                .push(text(
                    "Choose a socket path distinct from its lock and the profile storage files.",
                    "套接字、锁文件和配置文件不能重名。请将两端的 EVA_COMPANION_SOCKET 设为同一私有目录下的 eva.sock。",
                ));
            text("path_conflict", "路径冲突")
        }
        Ok(()) => {
            // Only the default XDG socket takes a separate runtime directory lock.
            if report.socket_source == SocketSource::Runtime
                && parent.canonicalize().ok() != dir.canonicalize().ok()
                && storage::check_lock_path(&parent.join("profile.lock")).is_err()
            {
                report.errors.push(text(
                    "Check the runtime directory's profile.lock. Use an owned 0600 regular file without aliases.",
                    "请检查运行时目录中的 profile.lock。应为当前用户的普通文件，权限为 0600，不能是符号链接或有其他硬链接。",
                ));
            }
            if storage::check_lock_path(&storage::socket_lock_path(&socket)).is_err() {
                report.errors.push(text(
                    "Check the socket lock (.lock). Use an owned 0600 regular file without aliases.",
                    "请检查套接字对应的锁文件（.lock）。应为当前用户的普通文件，权限为 0600，不能是符号链接或有其他硬链接。",
                ));
            }
            match fs::symlink_metadata(socket) {
                Ok(m) if storage::private_socket(&m) => {
                    text("private", "文件属性正常，未检查进程是否在线")
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => NO_SOCKET,
                _ => {
                    report.errors.push(text(
                        "Check the socket override. Expect an owned, private Unix socket.",
                        "请核对两端的套接字设置，确保 Unix 套接字属于当前用户、权限为 0600，且没有其他硬链接。",
                    ));
                    text("unsafe_or_inaccessible", "文件属性异常或无法访问")
                }
            }
        }
    };
    if report.socket.json == NO_SOCKET.json {
        report.notes.push(text(
            "No socket found. Check daemon startup and the socket selection in both processes.",
            "请确认协调器已启动，并核对终端和协调器的套接字路径。",
        ));
    }
    report
}

pub fn run(mut arguments: impl Iterator<Item = OsString>) -> io::Result<()> {
    let usage = || io::Error::other("usage: jcompaniond --doctor PRIVATE_PROFILE_DIRECTORY [--zh]");
    let dir = arguments
        .next()
        .filter(|arg| arg != "--zh")
        .ok_or_else(usage)?;
    let chinese = match arguments.next() {
        None => false,
        Some(flag) if flag == "--zh" && arguments.next().is_none() => true,
        _ => return Err(usage()),
    };
    let report = inspect(Path::new(&dir));
    if chinese {
        report.print_zh();
    } else {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    if report.errors.is_empty() {
        Ok(())
    } else if chinese {
        Err(io::Error::other("本地检查未通过"))
    } else {
        Err(io::Error::other("local checks failed"))
    }
}

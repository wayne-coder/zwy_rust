//! 本程序自己的数据目录：**exe 同级目录**下的 `XZG_Data`。
//!
//! 所有配置、业务数据、密钥缓存、登录记忆、OCR 模型、临时解密库和日志都放在
//! 这个目录里，方便整包拷走（便携部署）。微信原始数据仍然只从微信安装目录
//! 只读，不在这里。
//!
//! - 目录不存在时自动创建；
//! - exe 所在目录不可写（例如装在 `Program Files`）时，退回
//!   `%LOCALAPPDATA%\WechatViewer`，保证程序仍能启动；
//! - exe 是从压缩包的临时解压目录运行时，也退回用户目录，避免临时目录被
//!   清理后「配置看起来全丢了」；
//! - 首次创建 `XZG_Data` 时，会把旧版 `%LOCALAPPDATA%\WechatViewer` 和上一次
//!   使用的 `XZG_Data` 里的配置复制过来（不删除旧文件），避免升级 / 移动 exe
//!   后设置丢失。

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// 新数据目录名（exe 同级）。
const DIR_NAME: &str = "XZG_Data";
/// 旧数据目录名（`%LOCALAPPDATA%` 下）。
const LEGACY_DIR_NAME: &str = "WechatViewer";
/// 记录上一次实际使用的 `XZG_Data` 路径，exe 换目录时据此把配置带过来。
const POINTER_FILE: &str = ".last-data-dir";

/// 需要从旧目录迁移的配置 / 本地数据文件。
const MIGRATE_FILES: &[&str] = &[
    "keywords.txt",
    "replacements.txt",
    "odds.txt",
    "groups.txt",
    "info_codes.txt",
    "draws.txt",
    "reference_filter.txt",
    "edits.txt",
    "times.txt",
    "doubt.txt",
    "revoked.txt",
    "xiaoma_offsets.txt",
    "keys.dat",
    ".auth-remember",
    "server.json",
];

/// 判断目录里是否已经有真正的用户配置（只有 work / 日志不算）。
const CORE_FILES: &[&str] = &[
    "keywords.txt",
    "replacements.txt",
    "odds.txt",
    "groups.txt",
    "info_codes.txt",
    "draws.txt",
];

/// PaddleOCR 目录下的文件，首次迁移时一并复制。
const PADDLE_FILES: &[&str] = &[
    "det.onnx",
    "rec.onnx",
    "onnxruntime.dll",
    "ppocr_keys.txt",
];

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 数据根目录。第一次调用时解析、创建并做一次性迁移。
pub fn dir() -> &'static Path {
    DATA_DIR.get_or_init(resolve).as_path()
}

/// 数据根目录下的文件路径。
pub fn path(name: &str) -> PathBuf {
    dir().join(name)
}

/// 临时解密库目录（退出时清空）。
pub fn work_dir() -> PathBuf {
    dir().join("work")
}

/// 旧版数据目录，仅用于兼容读取。
pub fn legacy_dir() -> PathBuf {
    local_app_data().join(LEGACY_DIR_NAME)
}

fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// 目录存在不代表可写（例如 `Program Files` 下的只读目录）。
fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(".write-test");
    match fs::write(&probe, b"") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn norm(path: &Path) -> String {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    path.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_lowercase()
}

/// `child` 是否在 `parent` 目录下（Windows 路径按忽略大小写比较）。
fn is_under(child: &Path, parent: &Path) -> bool {
    let child = norm(child);
    let parent = norm(parent);
    child == parent || child.starts_with(&(parent + "\\"))
}

/// exe 是否位于系统临时目录（压缩包直接运行时常见），这种目录随时会被清理。
fn exe_in_temp(base: &Path) -> bool {
    is_under(base, &std::env::temp_dir())
}

fn resolve() -> PathBuf {
    if let Some(base) = exe_dir() {
        if !exe_in_temp(&base) {
            let candidate = base.join(DIR_NAME);
            let existed = candidate.is_dir();
            if fs::create_dir_all(&candidate).is_ok() && dir_writable(&candidate) {
                // 新建目录，或目录里只有临时文件 / 日志（之前保存失败过）时，
                // 都从旧位置补一次缺失的配置。
                if !existed || !core_present(&candidate) {
                    migrate_legacy(&candidate);
                }
                write_pointer(&candidate);
                return candidate;
            }
        }
    }
    // exe 同级不可写或只是临时解压目录：退回旧位置，避免配置随临时目录一起丢失。
    let fallback = legacy_dir();
    let _ = fs::create_dir_all(&fallback);
    fallback
}

fn pointer_path() -> PathBuf {
    legacy_dir().join(POINTER_FILE)
}

fn read_pointer() -> Option<PathBuf> {
    let text = fs::read_to_string(pointer_path()).ok()?;
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(PathBuf::from(text))
    }
}

fn write_pointer(dir: &Path) {
    let _ = fs::create_dir_all(legacy_dir());
    let _ = fs::write(pointer_path(), dir.to_string_lossy().as_bytes());
}

/// 首次创建 `XZG_Data` 时，把旧目录里的配置复制过来。
fn migrate_legacy(new_dir: &Path) {
    // exe 换了一个文件夹：优先把上一次使用的 XZG_Data 带过来（它比
    // LOCALAPPDATA 里的旧文件新），旧目录只补新目录还没有的文件。
    if let Some(previous) = read_pointer() {
        if !same_path(&previous, new_dir) && previous.is_dir() {
            migrate_from(&previous, new_dir);
        }
    }
    migrate_from(&legacy_dir(), new_dir);
}

fn same_path(a: &Path, b: &Path) -> bool {
    norm(a) == norm(b)
}

fn core_present(dir: &Path) -> bool {
    CORE_FILES.iter().any(|name| dir.join(name).is_file())
}

fn migrate_from(src_dir: &Path, new_dir: &Path) {
    if !src_dir.is_dir() {
        return;
    }
    for name in MIGRATE_FILES {
        let dst = new_dir.join(name);
        if dst.exists() {
            continue;
        }
        let src = src_dir.join(name);
        if src.is_file() {
            let _ = fs::copy(&src, &dst);
        }
    }
    // OCR 模型较大，只在旧目录存在、新目录还没有时复制一次。
    let src_models = src_dir.join("paddleocr");
    if src_models.is_dir() {
        let dst_models = new_dir.join("paddleocr");
        if fs::create_dir_all(&dst_models).is_ok() {
            for name in PADDLE_FILES {
                let dst = dst_models.join(name);
                if dst.exists() {
                    continue;
                }
                let src = src_models.join(name);
                if src.is_file() {
                    let _ = fs::copy(&src, &dst);
                }
            }
        }
    }
}

// ---------------- 可靠的文本读写 ----------------

fn tmp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "data".to_string());
    path.with_file_name(format!("{name}.tmp"))
}

/// 读取配置：主文件不存在或比临时文件旧时，用临时文件兜底。
///
/// 临时文件是「写一半就退出」留下的；保存成功时会被 rename 走。
pub fn read_text(path: &Path) -> Option<String> {
    let main = fs::read_to_string(path).ok();
    let tmp = fs::read_to_string(tmp_path(path)).ok();
    match (main, tmp) {
        (Some(main), Some(tmp)) => {
            let main_time = fs::metadata(path).and_then(|m| m.modified()).ok();
            let tmp_time = fs::metadata(tmp_path(path))
                .and_then(|m| m.modified())
                .ok();
            if matches!((main_time, tmp_time), (Some(a), Some(b)) if b > a) {
                // 临时文件更新：提升为主文件，避免下次又读到旧内容。
                let _ = fs::rename(tmp_path(path), path);
                Some(tmp)
            } else {
                Some(main)
            }
        }
        (Some(main), None) => Some(main),
        (None, Some(tmp)) => {
            let _ = fs::rename(tmp_path(path), path);
            Some(tmp)
        }
        (None, None) => None,
    }
}

pub fn save_text(path: &Path, text: &str) -> bool {
    save_bytes(path, text.as_bytes())
}

/// 保存配置：先写临时文件再替换。
///
/// Windows 上目标文件被杀软 / 同步盘短暂占用时 `rename` 会失败；这里重试几次，
/// 仍失败就直接覆盖目标文件，并把错误追加到 `save_error.log`。不再静默丢配置。
pub fn save_bytes(path: &Path, data: &[u8]) -> bool {
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let tmp = tmp_path(path);
    for attempt in 0..3 {
        if fs::write(&tmp, data).is_ok() && fs::rename(&tmp, path).is_ok() {
            return true;
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    match fs::write(path, data) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            true
        }
        Err(e) => {
            log_save_error(path, &e);
            false
        }
    }
}

fn log_save_error(path: &Path, err: &std::io::Error) {
    let Some(dir) = path.parent() else {
        return;
    };
    let line = format!(
        "{}  保存失败：{}（{}）\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        path.display(),
        err
    );
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("save_error.log"))
    {
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_dir_is_under_local_app_data() {
        let expected = local_app_data().join(LEGACY_DIR_NAME);
        assert_eq!(legacy_dir(), expected);
    }

    #[test]
    fn migrate_files_are_well_known_names() {
        // 迁移列表里的文件都不带路径分隔符，避免拼出目录外的路径。
        for name in MIGRATE_FILES.iter().chain(PADDLE_FILES.iter()) {
            assert!(!name.contains(['/', '\\']), "bad file name: {name}");
        }
    }

    #[test]
    fn tmp_path_is_next_to_target() {
        let p = Path::new(r"D:\app\XZG_Data\groups.txt");
        assert_eq!(tmp_path(p), Path::new(r"D:\app\XZG_Data\groups.txt.tmp"));
    }

    #[test]
    fn path_under_check_handles_separators() {
        let root = Path::new(r"D:\app\XZG_Data");
        assert!(is_under(Path::new(r"D:\app\XZG_Data\a.txt"), root));
        assert!(is_under(Path::new(r"d:\APP\xzg_data\a.txt"), root));
        assert!(!is_under(Path::new(r"D:\app\XZG_Data2"), root));
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wxv-appdata-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn save_then_read_roundtrips_without_tmp_file() {
        let dir = test_dir("roundtrip");
        let path = dir.join("groups.txt");
        assert!(save_text(&path, "hello\nworld"));
        assert_eq!(read_text(&path).as_deref(), Some("hello\nworld"));
        assert!(!tmp_path(&path).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_text_recovers_newer_tmp_file() {
        let dir = test_dir("recover");
        let path = dir.join("groups.txt");
        fs::write(&path, "old").unwrap();
        // 模拟「写入了临时文件，但还没来得及 rename 就退出」。
        std::thread::sleep(Duration::from_millis(20));
        fs::write(tmp_path(&path), "new").unwrap();
        assert_eq!(read_text(&path).as_deref(), Some("new"));
        // 读的时候会顺手提升为主文件。
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        let _ = fs::remove_dir_all(&dir);
    }
}

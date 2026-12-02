//! 本程序自己的数据目录：**exe 同级目录**下的 `XZG_Data`。
//!
//! 所有配置、业务数据、密钥缓存、登录记忆、OCR 模型、临时解密库和日志都只从
//! 这个目录读写，方便整包拷走（便携部署）。微信原始数据仍然只从微信安装目录
//! 只读，不在这里。
//!
//! - 目录不存在时自动创建；
//! - 不使用 `%LOCALAPPDATA%`，也不从其它位置迁移或读取数据；
//! - exe 所在目录不可写时保存会失败并写入 `save_error.log`，不会改读别的目录。

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

/// 数据目录名（exe 同级）。
const DIR_NAME: &str = "XZG_Data";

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

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// 数据目录：始终是 `<exe 所在目录>\XZG_Data`，不存在时创建。
fn resolve() -> PathBuf {
    let base = exe_dir()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join(DIR_NAME);
    let _ = fs::create_dir_all(&dir);
    dir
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
    fn tmp_path_is_next_to_target() {
        let p = Path::new(r"D:\app\XZG_Data\groups.txt");
        assert_eq!(tmp_path(p), Path::new(r"D:\app\XZG_Data\groups.txt.tmp"));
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

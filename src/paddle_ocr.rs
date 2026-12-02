//! PaddleOCR 离线识别：PP-OCRv4 检测 + 识别，ONNX Runtime 推理。
//!
//! 模型目录（默认 `<exe>/XZG_Data/paddleocr/`，也认 exe 同级的 `paddleocr/`
//! 和旧版 `%LOCALAPPDATA%\WechatViewer\paddleocr\`）：
//!
//! ```text
//! det.onnx            文本检测（官方 PP-OCRv4 det 即可）
//! rec.onnx            文本识别（官方模型或用自己的字典微调）
//! ppocr_keys.txt      识别字典，一字一行；缺省时按当前关键词自动生成
//! onnxruntime.dll     ONNX Runtime（也可以放在 exe 同目录）
//! ```
//!
//! 字典与模型必须匹配：
//! - `rec.onnx` 的类别数 = 字典字数 + 1（无空格）或 +2（有空格）时，直接按字典解码；
//! - 类别数是官方中文模型的 6625 类时，用内嵌的官方字典做映射，只允许输出
//!   当前小字典里的字（约束解码）。这样在还没有专属模型时也能先跑起来；
//! - 两种都对不上时返回错误并回退系统 OCR，避免静默乱码。
//!
//! 推理库采用 `ort`（动态加载 onnxruntime.dll）：保持单 exe 构建，不依赖 C 编译器。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use image::RgbImage;
use ort::session::Session;
use ort::value::{Tensor, ValueType};

use crate::ocr::Bitmap;

/// 内嵌的 PP-OCRv4 官方中文字典：用于「官方模型 + 有限小字典」的约束解码。
const OFFICIAL_DICT: &str = include_str!("../assets/ppocr_keys_official.txt");

const DET_LIMIT: f32 = 960.0;
const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];
const DET_THRESH: f32 = 0.3;
const BOX_THRESH: f32 = 0.6;
const UNCLIP: f32 = 1.5;
const REC_HEIGHT: usize = 48;
const REC_MIN_WIDTH: usize = 320;
const REC_MAX_WIDTH: usize = 4000;
/// 与 PaddleOCR 的 `drop_score` 一致：整行平均置信度低于它就不输出。
const DROP_SCORE: f32 = 0.5;

/// OCR 模型目录：优先 `<exe>/XZG_Data/paddleocr`，也认 exe 同级的
/// `paddleocr` 目录和旧版 `%LOCALAPPDATA%\WechatViewer\paddleocr`。
pub fn model_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("WECHAT_VIEWER_PADDLE_DIR") {
        return PathBuf::from(dir);
    }
    let data = app_data_dir().join("paddleocr");
    if has_models(&data) {
        return data;
    }
    if let Some(exe) = exe_dir() {
        let beside = exe.join("paddleocr");
        if has_models(&beside) {
            return beside;
        }
    }
    // 从旧版本升级：模型还留在 LOCALAPPDATA 时继续可用。
    let legacy = crate::app_data::legacy_dir().join("paddleocr");
    if legacy != data && has_models(&legacy) {
        return legacy;
    }
    data
}

fn has_models(dir: &Path) -> bool {
    dir.join("det.onnx").is_file() || dir.join("rec.onnx").is_file()
}

fn app_data_dir() -> PathBuf {
    crate::app_data::dir().to_path_buf()
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

fn dict_path(dir: &Path) -> PathBuf {
    dir.join("ppocr_keys.txt")
}

fn find_dll(dir: &Path) -> Option<PathBuf> {
    let mut candidates = vec![dir.join("onnxruntime.dll")];
    if let Some(exe) = exe_dir() {
        candidates.push(exe.join("onnxruntime.dll"));
        candidates.push(exe.join("paddleocr").join("onnxruntime.dll"));
    }
    candidates.push(app_data_dir().join("onnxruntime.dll"));
    let legacy = crate::app_data::legacy_dir();
    candidates.push(legacy.join("onnxruntime.dll"));
    candidates.push(legacy.join("paddleocr").join("onnxruntime.dll"));
    candidates.into_iter().find(|p| p.is_file())
}

/// 模型是否齐备（会顺便补写缺失的字典文件）。
pub fn available() -> bool {
    let dir = model_dir();
    if !(dir.join("det.onnx").is_file()
        && dir.join("rec.onnx").is_file()
        && find_dll(&dir).is_some())
    {
        return false;
    }
    ensure_dict(&dir).is_ok()
}

/// 缺字典时按当前关键词生成小字典；已有文件绝不覆盖（训练和推理必须用同一份）。
fn ensure_dict(dir: &Path) -> Result<PathBuf, String> {
    let path = dict_path(dir);
    if path.is_file() {
        return Ok(path);
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("创建模型目录失败：{e}"))?;
    let text = crate::ocr::dict_text(&crate::keywords::load());
    std::fs::write(&path, text).map_err(|e| format!("写入识别字典失败：{e}"))?;
    Ok(path)
}

/// 读 PaddleOCR 字典：一字一行；允许空行和单独的「空格」行。
fn read_dict(path: &Path) -> Result<Vec<char>, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("读取识别字典 {} 失败：{e}", path.display()))?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let mut chars = Vec::new();
    for (i, line) in raw.lines().enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let mut it = line.chars();
        let Some(c) = it.next() else { continue };
        if it.next().is_some() {
            return Err(format!(
                "识别字典第 {} 行不是单个字符：{line:?}（PaddleOCR 字典要求一行一个字）",
                i + 1
            ));
        }
        chars.push(c);
    }
    if chars.is_empty() {
        return Err("识别字典为空".to_string());
    }
    Ok(chars)
}

fn official_dict() -> Vec<char> {
    OFFICIAL_DICT
        .lines()
        .filter_map(|line| {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let mut it = line.chars();
            let c = it.next()?;
            it.next().is_none().then_some(c)
        })
        .collect()
}

// ── 解码器 ───────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// 模型就是按当前字典训练的：直接按下标取字。
    Direct,
    /// 官方模型：只用当前字典里的字参与竞争。
    Constrained,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Mode::Direct => "字典直连",
            Mode::Constrained => "官方模型 + 小字典约束",
        }
    }
}

struct Decoder {
    /// 下标 1..=chars.len() 对应的字（不含 CTC blank）。
    chars: Vec<char>,
    /// 空格字符的下标；模型没有空格类时为 None。
    space_index: Option<usize>,
    /// 仅约束模式：每个类别是否允许输出。
    allowed: Option<Vec<bool>>,
    classes: usize,
    mode: Mode,
}

impl Decoder {
    fn new(dict: &[char], classes: usize) -> Result<Self, String> {
        if classes == dict.len() + 2 {
            return Ok(Self {
                chars: dict.to_vec(),
                space_index: Some(dict.len() + 1),
                allowed: None,
                classes,
                mode: Mode::Direct,
            });
        }
        if classes == dict.len() + 1 {
            return Ok(Self {
                chars: dict.to_vec(),
                space_index: None,
                allowed: None,
                classes,
                mode: Mode::Direct,
            });
        }
        let official = official_dict();
        if classes == official.len() + 2 || classes == official.len() + 1 {
            let small: HashSet<char> = dict.iter().copied().collect();
            let mut allowed = vec![false; classes];
            allowed[0] = true;
            for (i, c) in official.iter().enumerate() {
                if small.contains(c) {
                    allowed[i + 1] = true;
                }
            }
            let space_index = (classes == official.len() + 2).then_some(official.len() + 1);
            if let Some(i) = space_index {
                allowed[i] = true;
            }
            return Ok(Self {
                chars: official,
                space_index,
                allowed: Some(allowed),
                classes,
                mode: Mode::Constrained,
            });
        }
        Err(format!(
            "识别模型输出 {classes} 类，与字典 {} 字不匹配；请放入用该字典微调的 rec.onnx，\
             或换回官方中文模型（6625 类）",
            dict.len()
        ))
    }

    fn decode(&self, probs: &[f32], steps: usize, classes: usize) -> (String, f32) {
        if classes != self.classes {
            return (String::new(), 0.0);
        }
        let mut out = String::new();
        let mut kept = Vec::new();
        let mut last = usize::MAX;
        for t in 0..steps {
            let row = &probs[t * classes..(t + 1) * classes];
            let mut best = 0usize;
            let mut bestv = f32::NEG_INFINITY;
            for (i, &v) in row.iter().enumerate() {
                if self.allowed.as_ref().is_some_and(|a| !a[i]) {
                    continue;
                }
                if v > bestv {
                    bestv = v;
                    best = i;
                }
            }
            if best == 0 || best == last {
                last = best;
                continue;
            }
            last = best;
            if best <= self.chars.len() {
                out.push(self.chars[best - 1]);
                kept.push(bestv);
            } else if Some(best) == self.space_index {
                out.push(' ');
                kept.push(bestv);
            }
        }
        let score = if kept.is_empty() {
            0.0
        } else {
            kept.iter().sum::<f32>() / kept.len() as f32
        };
        (out, score)
    }
}

// ── 引擎 ─────────────────────────────────────────────────────────────────

struct Engine {
    _env: ort::environment::Environment,
    det: Session,
    rec: Session,
    decoder: Decoder,
}

/// VC++ 运行库文件名（onnxruntime.dll 直接依赖这四个）。
#[cfg(windows)]
const RUNTIME_DLLS: [&str; 4] = [
    "VCRUNTIME140.dll",
    "VCRUNTIME140_1.dll",
    "MSVCP140.dll",
    "MSVCP140_1.dll",
];

// 直接声明这两个 Win32 API，避免给 `windows-sys` 增加 feature 后
// 引发 GNU 工具链对 `dlltool.exe` 的依赖。
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(
        lp_lib_file_name: *const u16,
        h_file: *mut core::ffi::c_void,
        dw_flags: u32,
    ) -> *mut core::ffi::c_void;
    fn FreeLibrary(h_lib_module: *mut core::ffi::c_void) -> i32;
}

/// 从模型目录按完整路径预加载 VC++ 运行库。
///
/// `ort` 用 `LoadLibraryExW(path, 0, 0)` 加载 onnxruntime.dll，这种加载方式
/// 找依赖时只查 **exe 目录 / System32 / Windows / 当前目录 / PATH**，不会查
/// onnxruntime.dll 自己所在的目录。因此放在 `XZG_Data/paddleocr/` 里的运行库
/// 若不先加载，目标机没装 VC++ 运行库时仍会报 126。
/// 提前按完整路径加载后，onnxruntime.dll 的导入会直接复用它。
#[cfg(windows)]
fn preload_runtime_dlls(dir: &Path) -> Option<(&'static str, u32)> {
    use std::os::windows::ffi::OsStrExt;

    for name in RUNTIME_DLLS {
        let path = dir.join(name);
        if !path.is_file() {
            continue;
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: wide 以 NUL 结尾且在调用期间存活。
        // 成功后故意不 FreeLibrary，让模块保持加载供 onnxruntime.dll 解析导入。
        let handle = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0) };
        if handle.is_null() {
            let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
            return Some((name, code));
        }
    }
    None
}

/// 用 Win32 API 重新加载 DLL，取出失败时的具体错误码（126/193/5/1114…）。
/// flags 必须与 `ort`/libloading 一致（0），否则测出来的结果和实际加载不一致。
#[cfg(windows)]
fn dll_load_error_code(path: &Path) -> Option<u32> {
    use std::os::windows::ffi::OsStrExt;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: wide 以 NUL 结尾且在调用期间存活；成功得到的句柄立即释放。
    unsafe {
        let handle = LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0);
        if handle.is_null() {
            Some(std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32)
        } else {
            FreeLibrary(handle);
            None
        }
    }
}

#[cfg(windows)]
fn describe_load_error(code: u32) -> &'static str {
    match code {
        126 => "找不到依赖 DLL：通常是缺少 VC++ 运行库；Windows 7 缺系统 API 也会报此错",
        127 => "找不到指定的过程：DLL 版本不匹配或被同名文件替换",
        193 => "不是有效的 Win32 程序：32/64 位不匹配，或 onnxruntime.dll 已损坏",
        5 => "拒绝访问：被杀毒软件拦截、权限不足或文件被占用",
        1114 => "DLL 初始化例程失败",
        998 => "无法读取文件：路径无权限或文件损坏",
        87 => "参数错误：DLL 路径无效",
        _ => "未知错误",
    }
}

impl Engine {
    fn load() -> Result<Self, String> {
        let dir = model_dir();
        let det_path = dir.join("det.onnx");
        let rec_path = dir.join("rec.onnx");
        if !det_path.is_file() || !rec_path.is_file() {
            return Err(format!(
                "模型目录 {} 缺少 det.onnx 或 rec.onnx",
                dir.display()
            ));
        }
        let dll = find_dll(&dir).ok_or_else(|| {
            format!(
                "找不到 onnxruntime.dll（可放在 {} 或 exe 同目录）",
                dir.display()
            )
        })?;
        let dict_file = ensure_dict(&dir)?;
        let dict = read_dict(&dict_file)?;

        // 先把模型目录里的 VC++ 运行库按完整路径加载进来，再加载 onnxruntime.dll。
        #[cfg(windows)]
        let preload_failure = preload_runtime_dlls(&dir);

        let env = ort::init_from(&dll)
            .map_err(|e| {
                let mut msg = format!("加载 {} 失败：{e}", dll.display());
                if msg.contains("LoadLibraryEx") {
                    #[cfg(windows)]
                    if let Some((name, code)) = preload_failure {
                        msg.push_str(&format!(
                            "\n加载运行库 {name} 失败，Win32 错误码 {code}：{}",
                            describe_load_error(code)
                        ));
                    }
                    #[cfg(windows)]
                    if let Some(code) = dll_load_error_code(&dll) {
                        msg.push_str(&format!(
                            "\nWin32 错误码 {code}：{}",
                            describe_load_error(code)
                        ));
                    }
                    msg.push_str(
                        "\n\n常见原因：缺少 Microsoft Visual C++ 2015–2022 x64 运行库，\
                         或 onnxruntime.dll 被锁定/损坏。\n\
                         解决办法：安装 vc_redist.x64.exe，或把 msvcp140.dll、msvcp140_1.dll、\
                         vcruntime140.dll、vcruntime140_1.dll 放到小掌柜.exe 同目录，\
                         或放到模型目录（与 onnxruntime.dll 同目录）后重试。\n\
                         若目标机是 Windows 7：ONNX Runtime 1.19 不支持，需要 Windows 10 及以上。",
                    );
                }
                msg
            })?
            .build()
            .map_err(|e| format!("初始化 ONNX Runtime 失败：{e}"))?;
        let det = Session::builder(&env)
            .map_err(|e| format!("创建检测会话失败：{e}"))?
            .commit_from_file(&det_path)
            .map_err(|e| format!("加载 {} 失败：{e}", det_path.display()))?;
        let rec = Session::builder(&env)
            .map_err(|e| format!("创建识别会话失败：{e}"))?
            .commit_from_file(&rec_path)
            .map_err(|e| format!("加载 {} 失败：{e}", rec_path.display()))?;

        let classes = rec_classes(&rec)?;
        let decoder = Decoder::new(&dict, classes)?;
        Ok(Self {
            _env: env,
            det,
            rec,
            decoder,
        })
    }

    fn recognize(&mut self, bitmap: &Bitmap) -> Result<String, String> {
        let img = to_rgb(bitmap)?;
        let (dw, dh) = img.dimensions();
        let (input, rw, rh) = det_input(&img)?;
        let tensor = Tensor::from_array(([1usize, 3, rh, rw], input))
            .map_err(|e| format!("构造检测输入失败：{e}"))?;
        let outputs = self
            .det
            .run(ort::inputs![tensor])
            .map_err(|e| format!("检测模型推理失败：{e}"))?;
        let (shape, pred) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("读取检测结果失败：{e}"))?;
        if shape.len() != 4 {
            return Err(format!("检测结果形状异常：{shape:?}"));
        }
        let (ph, pw) = (shape[2] as usize, shape[3] as usize);
        if pred.len() < pw * ph || pw == 0 || ph == 0 {
            return Err("检测结果数据不完整".to_string());
        }
        // 按检测输出图（而不是缩放后的输入）映射回原图，和 PaddleOCR 一致。
        let boxes = det_boxes(
            pred,
            pw,
            ph,
            dw as f32 / pw as f32,
            dh as f32 / ph as f32,
        );
        let lines = group_lines(boxes, dw as i32, dh as i32);
        if lines.is_empty() {
            return Err("没有检测到文字".to_string());
        }

        let mut out = Vec::new();
        for line in lines {
            let (text, score) = run_rec(&mut self.rec, &self.decoder, &img, line)?;
            if !text.is_empty() && score >= DROP_SCORE {
                out.push(text);
            }
        }
        if out.is_empty() {
            return Err("识别结果为空".to_string());
        }
        Ok(out.join("\n"))
    }
}

/// 对一张已经裁好的行图跑识别：构造输入 → 推理 → 按字典解码。
fn run_rec(
    rec: &mut Session,
    decoder: &Decoder,
    img: &RgbImage,
    line: Rect,
) -> Result<(String, f32), String> {
    let (input, width) = rec_input(img, line);
    let tensor = Tensor::from_array(([1usize, 3, REC_HEIGHT, width], input))
        .map_err(|e| format!("构造识别输入失败：{e}"))?;
    let outputs = rec
        .run(ort::inputs![tensor])
        .map_err(|e| format!("识别模型推理失败：{e}"))?;
    let (shape, probs) = outputs[0]
        .try_extract_tensor::<f32>()
        .map_err(|e| format!("读取识别结果失败：{e}"))?;
    if shape.len() != 3 {
        return Err(format!("识别结果形状异常：{shape:?}"));
    }
    let (steps, classes) = (shape[1] as usize, shape[2] as usize);
    if probs.len() < steps * classes {
        return Err("识别结果数据不完整".to_string());
    }
    let (text, score) = decoder.decode(probs, steps, classes);
    Ok((text.trim().to_string(), score))
}

fn rec_classes(rec: &Session) -> Result<usize, String> {
    match rec.outputs()[0].dtype() {
        ValueType::Tensor { shape, .. } => match shape.last() {
            Some(&c) if c > 0 => Ok(c as usize),
            _ => Err("识别模型的类别数是动态的，无法确定字典".to_string()),
        },
        _ => Err("识别模型输出不是张量".to_string()),
    }
}

static ENGINE: OnceLock<Mutex<EngineSlot>> = OnceLock::new();

#[derive(Default)]
struct EngineSlot {
    engine: Option<Engine>,
    error: Option<String>,
    attempted: bool,
}

/// 记住一次加载结果：模型没装好时不必每次点识别都重新加载。
fn with_engine<T>(f: impl FnOnce(&mut Engine) -> Result<T, String>) -> Result<T, String> {
    let slot = ENGINE.get_or_init(|| Mutex::new(EngineSlot::default()));
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if !guard.attempted {
        guard.attempted = true;
        match Engine::load() {
            Ok(engine) => guard.engine = Some(engine),
            Err(e) => guard.error = Some(e),
        }
    }
    match guard.engine.as_mut() {
        Some(engine) => f(engine),
        None => Err(guard
            .error
            .clone()
            .unwrap_or_else(|| "PaddleOCR 未初始化".to_string())),
    }
}

/// 识别一张剪贴板位图。阻塞，必须在后台线程调用。
pub fn recognize(bitmap: &Bitmap) -> Result<String, String> {
    with_engine(|engine| engine.recognize(bitmap))
}

// ── 识别模型对比（离线实验） ───────────────────────────────────────────────

pub struct BenchReport {
    pub summary: String,
    /// 每行 `图片路径\t标注\t识别结果\t置信度`，便于人工看错例。
    pub lines_tsv: String,
}

/// 用指定 rec 模型 + 字典，对「图片路径<TAB>标注」文件逐行识别并统计准确率。
///
/// 只跑识别（不跑检测）：输入应当已经是单行裁剪图。对比两种模型时用同一份
/// 标签文件，分别指定各自的 rec.onnx 和字典即可。
pub fn bench(label_file: &Path, model: &Path, dict_path: &Path) -> Result<BenchReport, String> {
    let labels = read_labels(label_file)?;
    if labels.is_empty() {
        return Err(format!("{} 里没有样本", label_file.display()));
    }
    let dir = model.parent().unwrap_or_else(|| Path::new("."));
    let dll = find_dll(dir)
        .or_else(|| find_dll(&model_dir()))
        .ok_or_else(|| "找不到 onnxruntime.dll".to_string())?;
    #[cfg(windows)]
    let _ = preload_runtime_dlls(dir);

    let env = ort::init_from(&dll)
        .map_err(|e| format!("加载 {} 失败：{e}", dll.display()))?
        .build()
        .map_err(|e| format!("初始化 ONNX Runtime 失败：{e}"))?;
    let mut rec = Session::builder(&env)
        .map_err(|e| format!("创建识别会话失败：{e}"))?
        .commit_from_file(model)
        .map_err(|e| format!("加载 {} 失败：{e}", model.display()))?;
    let dict = read_dict(dict_path)?;
    let classes = rec_classes(&rec)?;
    let decoder = Decoder::new(&dict, classes)?;

    let mut exact = 0usize;
    let mut exact_norm = 0usize;
    let mut errors = 0usize;
    let mut chars = 0usize;
    let mut edits = 0usize;
    let mut score_sum = 0f64;
    let mut tsv = String::new();
    let total = labels.len();
    for (i, (path, expected)) in labels.iter().enumerate() {
        if i % 50 == 0 {
            eprintln!("[{i}/{total}] {path}");
        }
        let img = match image::open(path) {
            Ok(img) => img.to_rgb8(),
            Err(e) => {
                errors += 1;
                tsv.push_str(&format!(
                    "{}\t{}\t<读图失败：{}>\t0\n",
                    tsv_escape(path),
                    tsv_escape(expected),
                    tsv_escape(&e.to_string())
                ));
                continue;
            }
        };
        let (w, h) = img.dimensions();
        let line = Rect {
            x1: 0,
            y1: 0,
            x2: w as i32,
            y2: h as i32,
            score: 1.0,
        };
        let (got, score) = run_rec(&mut rec, &decoder, &img, line)?;
        let want = expected.trim();
        if got == want {
            exact += 1;
        }
        let want_norm = compact_text(want);
        let got_norm = compact_text(&got);
        if want_norm == got_norm {
            exact_norm += 1;
        }
        chars += want_norm.chars().count();
        edits += edit_distance(&want_norm, &got_norm);
        score_sum += score as f64;
        tsv.push_str(&format!(
            "{}\t{}\t{}\t{:.4}\n",
            tsv_escape(path),
            tsv_escape(want),
            tsv_escape(&got),
            score
        ));
    }

    let ok = total - errors;
    let pct = |n: usize| {
        if ok == 0 {
            0.0
        } else {
            n as f64 * 100.0 / ok as f64
        }
    };
    let cer = if chars == 0 {
        0.0
    } else {
        edits as f64 * 100.0 / chars as f64
    };
    let avg_score = if ok == 0 { 0.0 } else { score_sum / ok as f64 };
    let summary = format!(
        "OCR 识别对比\n\
         模型：{}\n\
         字典：{}（{} 字）\n\
         输出类别：{}，解码模式：{}\n\
         样本：{}（读图失败 {}）\n\
         完全一致（原样）：{}/{}（{:.2}%）\n\
         完全一致（去空白）：{}/{}（{:.2}%）\n\
         字符错误率 CER：{}/{}（{:.2}%）\n\
         平均置信度：{:.4}\n",
        model.display(),
        dict_path.display(),
        dict.len(),
        classes,
        decoder.mode.label(),
        total,
        errors,
        exact,
        ok,
        pct(exact),
        exact_norm,
        ok,
        pct(exact_norm),
        edits,
        chars,
        cer,
        avg_score,
    );
    Ok(BenchReport {
        summary,
        lines_tsv: tsv,
    })
}

fn read_labels(path: &Path) -> Result<Vec<(String, String)>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取标签文件 {} 失败：{e}", path.display()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.trim().is_empty() {
            continue;
        }
        let Some((path, label)) = line.split_once('\t') else {
            return Err(format!(
                "标签文件第 {} 行不是「图片路径<TAB>标注」",
                i + 1
            ));
        };
        out.push((path.trim().to_string(), label.to_string()));
    }
    Ok(out)
}

fn compact_text(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

fn tsv_escape(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

/// 字符级编辑距离（Levenshtein），按 Unicode 字符计。
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

// ── 状态 ─────────────────────────────────────────────────────────────────

pub struct Status {
    pub dir: PathBuf,
    pub det: bool,
    pub rec: bool,
    pub dll: Option<PathBuf>,
    pub dict_chars: usize,
    pub classes: Option<usize>,
    pub mode: Option<&'static str>,
    pub message: Option<String>,
}

pub fn status() -> Status {
    let dir = model_dir();
    let det = dir.join("det.onnx").is_file();
    let rec = dir.join("rec.onnx").is_file();
    let dll = find_dll(&dir);
    let mut st = Status {
        dir: dir.clone(),
        det,
        rec,
        dll,
        dict_chars: 0,
        classes: None,
        mode: None,
        message: None,
    };
    if det && rec {
        match ensure_dict(&dir).and_then(|p| read_dict(&p)) {
            Ok(dict) => st.dict_chars = dict.len(),
            Err(e) => st.message = Some(e),
        }
    } else if dict_path(&dir).is_file() {
        match read_dict(&dict_path(&dir)) {
            Ok(dict) => st.dict_chars = dict.len(),
            Err(e) => st.message = Some(e),
        }
    }
    if det && rec && st.dll.is_some() && st.message.is_none() {
        match with_engine(|engine| {
            Ok((engine.decoder.classes, engine.decoder.mode))
        }) {
            Ok((classes, mode)) => {
                st.classes = Some(classes);
                st.mode = Some(mode.label());
            }
            Err(e) => st.message = Some(e),
        }
    }
    st
}

// ── 图像转换 ─────────────────────────────────────────────────────────────

fn to_rgb(bitmap: &Bitmap) -> Result<RgbImage, String> {
    let mut rgb = Vec::with_capacity(bitmap.rgba.len() / 4 * 3);
    for p in bitmap.rgba.chunks_exact(4) {
        rgb.extend_from_slice(&p[..3]);
    }
    RgbImage::from_raw(bitmap.width, bitmap.height, rgb)
        .ok_or_else(|| "位图尺寸与像素数据不一致".to_string())
}

fn det_input(img: &RgbImage) -> Result<(Vec<f32>, usize, usize), String> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Err("图片为空".to_string());
    }
    let (wf, hf) = (w as f32, h as f32);
    let max_side = wf.max(hf);
    let ratio = if max_side > DET_LIMIT {
        DET_LIMIT / max_side
    } else {
        1.0
    };
    // PaddleOCR：resize 后对「除以 32 的商」四舍五入，而不是先取整再对齐。
    let round32 = |v: f32| {
        let n = (v * ratio / 32.0).round() as i64 * 32;
        n.max(32) as usize
    };
    let rw = round32(wf);
    let rh = round32(hf);
    let resized = image::imageops::resize(img, rw as u32, rh as u32, image::imageops::FilterType::Triangle);
    let plane = rh * rw;
    let mut data = vec![0f32; 3 * plane];
    for (i, p) in resized.pixels().enumerate() {
        // PaddleOCR 用 BGR 输入，归一化的 mean/std 也按 BGR 顺序。
        for c in 0..3 {
            data[c * plane + i] = (p[2 - c] as f32 / 255.0 - DET_MEAN[c]) / DET_STD[c];
        }
    }
    Ok((data, rw, rh))
}

// ── 检测后处理 ───────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
struct Rect {
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    score: f32,
}

/// 把检测概率图变成文字行框：阈值 → 8 邻域连通域 → 分数过滤 → 外扩。
///
/// PaddleOCR 用的是 OpenCV 轮廓 + 最小外接矩形；这里针对水平截图用连通域
/// 的轴对齐外框，效果一致而且不需要 OpenCV。
fn det_boxes(pred: &[f32], pw: usize, ph: usize, sx: f32, sy: f32) -> Vec<Rect> {
    let n = pw * ph;
    let mut visited = vec![false; n];
    let mut boxes = Vec::new();
    let mut stack = Vec::new();
    for start in 0..n {
        if visited[start] || pred[start] <= DET_THRESH {
            continue;
        }
        visited[start] = true;
        stack.push(start);
        let (mut minx, mut miny, mut maxx, mut maxy) = (pw, ph, 0usize, 0usize);
        while let Some(idx) = stack.pop() {
            let x = idx % pw;
            let y = idx / pw;
            minx = minx.min(x);
            maxx = maxx.max(x);
            miny = miny.min(y);
            maxy = maxy.max(y);
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx < 0 || ny < 0 || nx >= pw as i32 || ny >= ph as i32 {
                        continue;
                    }
                    let ni = ny as usize * pw + nx as usize;
                    if !visited[ni] && pred[ni] > DET_THRESH {
                        visited[ni] = true;
                        stack.push(ni);
                    }
                }
            }
        }
        let bw = (maxx - minx + 1) as f32;
        let bh = (maxy - miny + 1) as f32;
        if bw.min(bh) < 3.0 {
            continue;
        }
        // 与 PaddleOCR 的 box_score_fast 一致：框内平均概率。
        let mut sum = 0f64;
        for y in miny..=maxy {
            for x in minx..=maxx {
                sum += pred[y * pw + x] as f64;
            }
        }
        let score = (sum / (bw * bh) as f64) as f32;
        if score < BOX_THRESH {
            continue;
        }
        let d = bw * bh * UNCLIP / (2.0 * (bw + bh));
        boxes.push(Rect {
            x1: ((minx as f32 - d) * sx).floor().max(0.0) as i32,
            y1: ((miny as f32 - d) * sy).floor().max(0.0) as i32,
            x2: ((maxx as f32 + d) * sx).ceil() as i32,
            y2: ((maxy as f32 + d) * sy).ceil() as i32,
            score,
        });
    }
    boxes
}

/// 按纵向重叠分行，再把同一行里挨得近的框并成一段，避免空格把一句话拆成
/// 多个识别结果。隔得很远（例如两列）则保留为两段。
fn group_lines(mut boxes: Vec<Rect>, img_w: i32, img_h: i32) -> Vec<Rect> {
    boxes.sort_by(|a, b| {
        (a.y1 + a.y2)
            .cmp(&(b.y1 + b.y2))
            .then(a.x1.cmp(&b.x1))
    });
    let mut groups: Vec<Vec<Rect>> = Vec::new();
    for b in boxes {
        let bh = (b.y2 - b.y1) as f32;
        let mut placed = false;
        if let Some(g) = groups.last_mut() {
            let gy1 = g.iter().map(|r| r.y1).min().unwrap_or(b.y1);
            let gy2 = g.iter().map(|r| r.y2).max().unwrap_or(b.y2);
            let overlap = (gy2.min(b.y2) - gy1.max(b.y1)) as f32;
            let gh = (gy2 - gy1) as f32;
            if overlap > 0.5 * bh.min(gh).max(1.0) {
                g.push(b);
                placed = true;
            }
        }
        if !placed {
            groups.push(vec![b]);
        }
    }
    let mut out = Vec::new();
    for mut group in groups {
        group.sort_by_key(|r| r.x1);
        let mut seg: Option<Rect> = None;
        for r in group {
            match seg {
                None => seg = Some(r),
                Some(mut s) => {
                    let h = (s.y2 - s.y1).max(r.y2 - r.y1) as f32;
                    if (r.x1 - s.x2) as f32 <= 0.8 * h {
                        s.x1 = s.x1.min(r.x1);
                        s.y1 = s.y1.min(r.y1);
                        s.x2 = s.x2.max(r.x2);
                        s.y2 = s.y2.max(r.y2);
                        s.score = s.score.max(r.score);
                        seg = Some(s);
                    } else {
                        out.push(clamp_rect(s, img_w, img_h));
                        seg = Some(r);
                    }
                }
            }
        }
        if let Some(s) = seg {
            out.push(clamp_rect(s, img_w, img_h));
        }
    }
    out
}

fn clamp_rect(mut r: Rect, w: i32, h: i32) -> Rect {
    r.x1 = r.x1.clamp(0, w - 1);
    r.y1 = r.y1.clamp(0, h - 1);
    r.x2 = r.x2.clamp(r.x1 + 1, w);
    r.y2 = r.y2.clamp(r.y1 + 1, h);
    r
}

// ── 识别预处理 ───────────────────────────────────────────────────────────

/// 抠出行图，缩放到高 48，右侧补零到 `max(320, 48*宽高比)`；BGR、[-1,1]。
fn rec_input(img: &RgbImage, r: Rect) -> (Vec<f32>, usize) {
    let cw = (r.x2 - r.x1).max(1) as u32;
    let ch = (r.y2 - r.y1).max(1) as u32;
    let crop = image::imageops::crop_imm(img, r.x1 as u32, r.y1 as u32, cw, ch).to_image();
    let ratio = cw as f32 / ch as f32;
    let max_wh_ratio = (REC_MIN_WIDTH as f32 / REC_HEIGHT as f32).max(ratio);
    let width = ((REC_HEIGHT as f32 * max_wh_ratio) as usize)
        .min(REC_MAX_WIDTH)
        .max(REC_MIN_WIDTH);
    let resized_w = (((REC_HEIGHT as f32 * ratio).ceil() as usize).min(width)).max(1);
    let resized = image::imageops::resize(
        &crop,
        resized_w as u32,
        REC_HEIGHT as u32,
        image::imageops::FilterType::Triangle,
    );
    let plane = REC_HEIGHT * width;
    let mut data = vec![0f32; 3 * plane];
    for (i, p) in resized.pixels().enumerate() {
        let y = i / resized_w;
        let x = i % resized_w;
        let off = y * width + x;
        // BGR，(v/255 - 0.5) / 0.5
        data[off] = (p[2] as f32 / 255.0 - 0.5) / 0.5;
        data[plane + off] = (p[1] as f32 / 255.0 - 0.5) / 0.5;
        data[2 * plane + off] = (p[0] as f32 / 255.0 - 0.5) / 0.5;
    }
    (data, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_distance_counts_char_edits() {
        assert_eq!(edit_distance("三中三", "三中三"), 0);
        assert_eq!(edit_distance("三中三", "三申三"), 1);
        assert_eq!(edit_distance("", "abc"), 3);
        assert_eq!(edit_distance("abc", ""), 3);
    }

    #[test]
    fn compact_text_drops_whitespace() {
        assert_eq!(compact_text(" 80 40\t40\n40 "), "80404040");
    }

    #[test]
    fn direct_decoder_matches_small_dict() {
        let dict = vec!['三', '中'];
        let dec = Decoder::new(&dict, dict.len() + 2).unwrap();
        assert_eq!(dec.mode, Mode::Direct);
        // 时间步：三 / blank / 中
        let logits = vec![
            0.0, 0.9, 0.1, 0.0, //
            0.9, 0.0, 0.0, 0.0, //
            0.0, 0.0, 0.8, 0.1,
        ];
        let (text, score) = dec.decode(&logits, 3, 4);
        assert_eq!(text, "三中");
        assert!(score > 0.8);
    }

    #[test]
    fn constrained_decoder_only_emits_small_dict() {
        let official = official_dict();
        let san = official.iter().position(|&c| c == '三').unwrap() + 1;
        let zhong = official.iter().position(|&c| c == '中').unwrap() + 1;
        let other = official.iter().position(|&c| c == '阿').unwrap() + 1;
        let classes = official.len() + 2;
        let dec = Decoder::new(&['三', '中'], classes).unwrap();
        assert_eq!(dec.mode, Mode::Constrained);

        let mut logits = vec![0f32; 2 * classes];
        // 第一步：不允许的「阿」概率最高，应被跳过，选「三」。
        logits[other] = 0.99;
        logits[san] = 0.7;
        // 第二步：「中」。
        logits[classes + zhong] = 0.8;
        let (text, _) = dec.decode(&logits, 2, classes);
        assert_eq!(text, "三中");
    }

    #[test]
    fn decoder_rejects_mismatched_classes() {
        let err = Decoder::new(&['三', '中'], 999).err().unwrap();
        assert!(err.contains("不匹配"), "{err}");
    }

    #[test]
    fn read_dict_rejects_multi_char_line() {
        let dir = std::env::temp_dir().join(format!("wxv_dict_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.txt");
        std::fs::write(&path, "三\n中中\n").unwrap();
        assert!(read_dict(&path).is_err());
        std::fs::write(&path, "三\n中\n").unwrap();
        assert_eq!(read_dict(&path).unwrap(), vec!['三', '中']);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn rect(x1: i32, y1: i32, x2: i32, y2: i32) -> Rect {
        Rect {
            x1,
            y1,
            x2,
            y2,
            score: 0.9,
        }
    }

    #[test]
    fn groups_same_line_and_keeps_columns_apart() {
        // 同一行、挨着的两段（空格处被切开）→ 合并。
        let lines = group_lines(
            vec![rect(10, 10, 50, 30), rect(52, 10, 120, 30)],
            200,
            100,
        );
        assert_eq!(lines.len(), 1);
        assert_eq!((lines[0].x1, lines[0].x2), (10, 120));

        // 同一行但隔得很远 → 两段。
        let lines = group_lines(
            vec![rect(10, 10, 40, 30), rect(150, 10, 190, 30)],
            200,
            100,
        );
        assert_eq!(lines.len(), 2);

        // 上下两行 → 两段。
        let lines = group_lines(
            vec![rect(10, 10, 80, 30), rect(10, 60, 80, 80)],
            200,
            100,
        );
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn det_resize_is_multiple_of_32_and_limits_long_side() {
        let img = RgbImage::new(1600, 900);
        let (data, rw, rh) = det_input(&img).unwrap();
        assert_eq!((rw % 32, rh % 32), (0, 0));
        assert!(rw.max(rh) <= DET_LIMIT as usize);
        assert_eq!(data.len(), 3 * rw * rh);
        // 1600×900 按长边缩到 960 附近，宽高比保持。
        assert!((rw as f32 / rh as f32 - 1600.0 / 900.0).abs() < 0.05);
    }
}

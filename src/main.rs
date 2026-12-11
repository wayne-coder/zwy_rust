#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_data;
mod auth;
mod avatars;
mod bill_image;
mod cache;
mod clipboard;
mod convert;
mod decrypt;
mod deleted;
mod doubt;
mod draw;
mod edits;
mod groups;
mod info_code;
mod keyextract;
mod keywords;
mod loader;
mod locate;
mod messages;
mod model;
mod ocr;
mod ocr_post;
mod odds;
mod oxr_ocr;
mod paddle_ocr;
mod prefs;
mod reconcile;
mod xiaoma_alerts;
mod reference;
mod replacements;
mod revoked;
mod risk;
mod settle;
mod sqlite;
mod times;
mod ui;
mod updater;
mod win_style;
mod xiaoma_dup;
mod xiaoma_merge;
mod xiaoma_offsets;

use eframe::egui;

// 由 build.rs 生成：有 assets/app.ico 或 assets/app.png 时返回窗口图标。
include!(concat!(env!("OUT_DIR"), "/app_icon.rs"));

/// GUI 子系统下 panic 信息看不到：同时写一份到临时目录，便于定位闪退。
fn install_panic_log() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let dir = crate::app_data::dir().to_path_buf();
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("panic.log"))
        {
            use std::io::Write;
            let when = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
            let _ = writeln!(f, "===== {when} =====");
            let _ = writeln!(f, "{info}");
            if let Some(loc) = info.location() {
                let _ = writeln!(f, "at {}:{}:{}", loc.file(), loc.line(), loc.column());
            }
            let _ = writeln!(f);
        }
        default(info);
    }));
}

/// 取 `--flag value` 形式参数的值。
fn flag_value(argv: &[String], flag: &str) -> Option<String> {
    argv.iter()
        .position(|a| a == flag)
        .and_then(|i| argv.get(i + 1))
        .cloned()
}

/// GUI 子系统下 stdout 不可靠：同时写一份到临时目录，命令行/脚本也能看。
fn write_cli_report(name: &str, text: &str) {
    let out = crate::app_data::path(name);
    if let Some(dir) = out.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&out, text);
}

fn ocr_status_report() -> String {
    use std::fmt::Write as _;
    let st = paddle_ocr::status();
    let yes = |ok: bool| if ok { "有" } else { "缺" };
    let mut s = String::new();
    let _ = writeln!(s, "PaddleOCR 状态");
    let _ = writeln!(s, "模型目录：{}", st.dir.display());
    let _ = writeln!(s, "检测模型 det.onnx：{}", yes(st.det));
    let _ = writeln!(s, "识别模型 rec.onnx：{}", yes(st.rec));
    match &st.dll {
        Some(p) => {
            let _ = writeln!(s, "onnxruntime.dll：{}", p.display());
        }
        None => {
            let _ = writeln!(s, "onnxruntime.dll：缺");
        }
    }
    let _ = writeln!(s, "识别字典：{} 字", st.dict_chars);
    if let Some(classes) = st.classes {
        let _ = writeln!(s, "识别模型类别数：{classes}");
    }
    if let Some(mode) = st.mode {
        let _ = writeln!(s, "识别模式：{mode}");
    }
    if let Some(msg) = &st.message {
        let _ = writeln!(s, "问题：{msg}");
    }
    let _ = writeln!(
        s,
        "联网识别：{}",
        if ocr::online_enabled() {
            "开（截图会上传到 free-oxr.somark.cn）"
        } else {
            "关（只用本机离线识别）"
        }
    );
    if !(st.det && st.rec && st.dll.is_some()) {
        let _ = writeln!(
            s,
            "提示：模型不全，识别图片会回退 Windows OCR。把 det.onnx、rec.onnx、\
             ppocr_keys.txt、onnxruntime.dll 放进上面的模型目录即可启用 PaddleOCR。"
        );
    }
    s
}

fn ocr_selftest(path: &str) -> Result<String, String> {
    if path.is_empty() {
        return Err("用法：--ocr-selftest <图片路径>".to_string());
    }
    let bitmap = load_bitmap(path)?;
    let text = paddle_ocr::recognize(&bitmap)?;
    Ok(text)
}

fn load_bitmap(path: &str) -> Result<ocr::Bitmap, String> {
    let img = image::open(path)
        .map_err(|e| format!("读取图片 {path} 失败：{e}"))?
        .into_rgba8();
    let (width, height) = img.dimensions();
    Ok(ocr::Bitmap {
        width,
        height,
        rgba: img.into_raw(),
    })
}

fn main() -> eframe::Result {
    install_panic_log();
    let argv: Vec<String> = std::env::args().collect();

    if let Some(i) = argv.iter().position(|a| a == "--import-test") {
        let user = argv.get(i + 1).cloned().unwrap_or_default();
        let result = loader::import_selftest(
            &user,
            argv.get(i + 2).map(String::as_str),
            argv.get(i + 3).map(String::as_str),
            argv.get(i + 4).map(String::as_str),
            argv.get(i + 5).and_then(|s| s.parse::<i64>().ok()),
        );
        loader::cleanup_temp();
        let out = crate::app_data::path("import_test.txt");
        if let Some(dir) = out.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        return match result {
            Ok(s) => {
                let _ = std::fs::write(&out, &s);
                println!("{s}");
                Ok(())
            }
            Err(e) => {
                eprintln!("消息自检失败:\n{e}");
                std::process::exit(1);
            }
        };
    }

    if argv.iter().any(|a| a == "--selftest") {
        let result = loader::selftest();
        loader::cleanup_temp();
        match result {
            Ok(s) => {
                // GUI 子系统下 stdout 不可用，写一份到临时目录，便于命令行/脚本查看。
                let out = crate::app_data::path("selftest.txt");
                if let Some(dir) = out.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(&out, &s);
                println!("{s}");
                return Ok(());
            }
            Err(e) => {
                eprintln!("自检失败:\n{e}");
                std::process::exit(1);
            }
        }
    }

    // 导出 OCR 识别字典：把当前关键词设置里的字符 + 数字符号写成一字一行的
    // PaddleOCR 字典文件，供训练专属模型和推理共用。
    if let Some(i) = argv.iter().position(|a| a == "--export-ocr-dict") {
        let path = argv
            .get(i + 1)
            .cloned()
            .unwrap_or_else(|| "ppocr_keys.txt".to_string());
        let text = ocr::dict_text(&keywords::load());
        match std::fs::write(&path, &text) {
            Ok(()) => {
                println!("已导出 {} 个字符到 {path}", text.lines().count());
                return Ok(());
            }
            Err(e) => {
                eprintln!("导出字典失败：{e}");
                std::process::exit(1);
            }
        }
    }

    // 查看 PaddleOCR 的模型/字典/运行库状态，方便确认有没有装好。
    if argv.iter().any(|a| a == "--ocr-status") {
        let report = ocr_status_report();
        write_cli_report("ocr_status.txt", &report);
        println!("{report}");
        return Ok(());
    }

    // 识别当前剪贴板图片（和界面上的「识别图片」同一条路径）。
    if argv.iter().any(|a| a == "--ocr-clipboard") {
        match ocr::recognize_clipboard() {
            Ok(text) => {
                write_cli_report("ocr_clipboard.txt", &text);
                println!("{text}");
                return Ok(());
            }
            Err(e) => {
                write_cli_report("ocr_clipboard.txt", &format!("识别失败：{e}"));
                eprintln!("识别失败：{e}");
                std::process::exit(1);
            }
        }
    }

    // 用指定图片跑一遍在线识别（会真的上传到 free-oxr.somark.cn）。
    if let Some(i) = argv.iter().position(|a| a == "--ocr-online-selftest") {
        let path = argv.get(i + 1).cloned().unwrap_or_default();
        if path.is_empty() {
            eprintln!("用法：--ocr-online-selftest <图片路径>");
            std::process::exit(1);
        }
        match load_bitmap(&path).and_then(|b| oxr_ocr::recognize(&b)) {
            Ok(text) => {
                write_cli_report("ocr_online_selftest.txt", &text);
                println!("{text}");
                return Ok(());
            }
            Err(e) => {
                write_cli_report("ocr_online_selftest.txt", &format!("联网识别失败：{e}"));
                eprintln!("联网识别失败：{e}");
                std::process::exit(1);
            }
        }
    }

    // 用标签文件对比识别模型：只跑 rec，不跑 det。
    // 用法：--ocr-bench <labels.txt> --model <rec.onnx> --dict <dict.txt> [--out <报告.txt>]
    if let Some(i) = argv.iter().position(|a| a == "--ocr-bench") {
        let labels = argv.get(i + 1).cloned().unwrap_or_default();
        let (Some(model), Some(dict)) =
            (flag_value(&argv, "--model"), flag_value(&argv, "--dict"))
        else {
            eprintln!(
                "用法：--ocr-bench <labels.txt> --model <rec.onnx> --dict <dict.txt> [--out <报告.txt>]"
            );
            std::process::exit(1);
        };
        if labels.is_empty() {
            eprintln!("缺少标签文件：--ocr-bench <labels.txt>");
            std::process::exit(1);
        }
        let out = flag_value(&argv, "--out")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| app_data::path("ocr_bench.txt"));
        match paddle_ocr::bench(
            std::path::Path::new(&labels),
            std::path::Path::new(&model),
            std::path::Path::new(&dict),
        ) {
            Ok(report) => {
                if let Some(dir) = out.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let lines_path = out.with_file_name(format!(
                    "{}.lines.tsv",
                    out.file_stem()
                        .map(|s| s.to_string_lossy())
                        .unwrap_or_default()
                ));
                let _ = std::fs::write(&out, &report.summary);
                let _ = std::fs::write(&lines_path, &report.lines_tsv);
                println!("{}", report.summary);
                println!("逐行结果：{}", lines_path.display());
                return Ok(());
            }
            Err(e) => {
                eprintln!("对比失败：{e}");
                std::process::exit(1);
            }
        }
    }

    // 用指定图片跑一遍 PaddleOCR，验证模型和字典是否匹配。
    if let Some(i) = argv.iter().position(|a| a == "--ocr-selftest") {
        let path = argv.get(i + 1).cloned().unwrap_or_default();
        match ocr_selftest(&path) {
            Ok(text) => {
                write_cli_report("ocr_selftest.txt", &text);
                println!("{text}");
                return Ok(());
            }
            Err(e) => {
                write_cli_report("ocr_selftest.txt", &format!("PaddleOCR 识别失败：{e}"));
                eprintln!("PaddleOCR 识别失败：{e}");
                std::process::exit(1);
            }
        }
    }

    // 启动后的后台静默更新检查改由 UI 层触发（ViewerApp::new 里会自动跑一次），
    // 发现新版后由「发现新版本」弹窗统一展示，避免在这里重复检查、结果没人看。

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1090.0, 780.0])
        // 最小宽度要能同时放下：成员条 72 + 注单消息 268 + 原文列 260 +
        // 明细表格最小 380（含分隔线 / 边距），同时顶部工具栏的分组按钮
        // 也不能互相遮挡——两者叠加后与默认宽度 1090 基本一致，再窄就会裁掉内容。
        .with_min_inner_size([1090.0, 520.0])
        // 标题栏图标右侧显示软件名与版本号。
        .with_title(concat!("小掌柜 v", env!("CARGO_PKG_VERSION")));
    if let Some(icon) = app_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "小掌柜",
        options,
        Box::new(|cc| {
            ui::install_fonts(&cc.egui_ctx);
            ui::install_style(&cc.egui_ctx);
            Ok(Box::new(ui::ViewerApp::new(&cc.egui_ctx)) as Box<dyn eframe::App>)
        }),
    )
}

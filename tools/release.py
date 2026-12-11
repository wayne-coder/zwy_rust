#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
小掌柜 一键打包 + 上传更新脚本

作用：把 release 产出的 exe 改名为「小掌柜v<版本>.exe」，计算 sha256，
      生成 manifest.json，再（可选）用 pscp 上传到京东云服务器的更新目录。

用法：
    python tools/release.py                 # 只生成产物，输出到 release_pkg/
    python tools/release.py --upload        # 生成并上传到服务器

依赖：
    - 打包：Python 内置库（hashlib / json / shutil），无需第三方包。
    - 上传：PuTTY 的 pscp.exe（已在 PATH，位于 D:\\PuTTY\\）。

命名规则：
    - 服务器上 exe 用 ASCII 名 `xiaozhanggui-v<版本>.exe`（规避 pscp 上传中文名
      被按 GBK 编码到 Linux 变乱码、导致 manifest url 与磁盘文件名对不上的 404）。
    - 客户端下载后会把 exe 重命名为「小掌柜v<版本>.exe」再落地替换，
      这样用户电脑上运行的 exe 名带版本号，一眼可辨。
"""

import hashlib
import json
import shutil
import subprocess
import sys
from pathlib import Path

# ── 可配置项 ──────────────────────────────────────────────────────────────
ROOT = Path(__file__).resolve().parent.parent          # 项目根目录
RELEASE_EXE = ROOT / "target" / "release" / "wechat_viewer.exe"
OUT_DIR = ROOT / "release_pkg"                          # 输出目录

# 服务器信息（上传用）
SERVER_HOST = "111.228.41.20"
SERVER_USER = "root"
SERVER_PASS = "Wwx113017"
# 服务器上更新目录（绝对路径）。manifest.json 和 exe 都放这里。
# 需保证该目录能被 nginx（8085 端口）以 /update/ 路径暴露，见 tools/nginx-update.conf。
SERVER_UPDATE_DIR = "/opt/xiaozhanggui/update"


# 版本号：从 Cargo.toml 读取，避免手工改两处。
def read_version() -> str:
    cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    for line in cargo.splitlines():
        line = line.strip()
        if line.startswith("version ="):
            return line.split("=")[1].strip().strip('"')
    raise SystemExit("无法从 Cargo.toml 读取版本号")


# 更新说明：从 RELEASE_NOTES.md 读取（放在项目根目录，每次发版前更新）。
# 文件格式（Markdown）：
#   - 以「### 分类」开头的段落，分类可为 新增/修复/优化/删除/其他；
#   - 段落下每一行「- 内容」即一条更新项；
#   - 第一段（通常是「新增」）的前 3~5 条会被抽为弹窗「精华」，
#     其余全部放进「完整日志」。
RELEASE_NOTES = ROOT / "RELEASE_NOTES.md"


def parse_release_notes() -> dict:
    """解析 RELEASE_NOTES.md，返回 {"highlights": [...], "full": [...]}。

    若文件不存在，返回空说明（弹窗将只显示版本号）。
    """
    if not RELEASE_NOTES.exists():
        print("      [提示] 未找到 RELEASE_NOTES.md，更新说明留空（可选）")
        return {"highlights": [], "full": []}

    highlights: list = []
    full: list = []
    cat = "其他"
    # 优先按 UTF-8 读；若文件被记事本存成了 GBK，回退 GBK 读取，避免中文乱码。
    try:
        raw_text = RELEASE_NOTES.read_text(encoding="utf-8")
    except UnicodeDecodeError:
        raw_text = RELEASE_NOTES.read_text(encoding="gbk")
    for raw in raw_text.splitlines():
        line = raw.strip()
        if not line:
            continue
        if line.startswith("###"):
            cat = line.lstrip("#").strip()
            continue
        if line.startswith("-"):
            text = line.lstrip("-").strip()
            if not text:
                continue
            # 「分类：内容」或「内容」两种写法都兼容
            if "：" in text or ":" in text:
                full.append(text)
            else:
                full.append(f"{cat}：{text}")
            # 精华只取「新增」分类的前几条（最多 4 条）
            if cat == "新增" and len(highlights) < 4:
                highlights.append({"type": cat, "text": text})
            elif cat in ("修复", "优化", "删除") and len(highlights) < 5:
                highlights.append({"type": cat, "text": text})

    return {"highlights": highlights, "full": full}


def build_asset(version: str) -> tuple[Path, Path]:
    """把 release exe 复制/改名为 ASCII 版 exe，计算 sha256，生成 manifest。

    返回 (exe 路径, manifest 路径)。
    """
    if not RELEASE_EXE.exists():
        raise SystemExit(f"找不到 release 产物：{RELEASE_EXE}\n请先运行 cargo build --release")

    OUT_DIR.mkdir(parents=True, exist_ok=True)

    # 服务器文件名用纯 ASCII（pscp 上传中文名会 GBK 乱码导致 404）。
    # 客户端下载后自行重命名为「小掌柜v<版本>.exe」。
    ascii_name = f"xiaozhanggui-v{version}.exe"
    exe_path = OUT_DIR / ascii_name

    print(f"[1/3] 生成 {ascii_name} ...")
    shutil.copyfile(RELEASE_EXE, exe_path)

    # sha256
    h = hashlib.sha256()
    with open(exe_path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    sha = h.hexdigest()

    # manifest.json（url 用相对地址，客户端会基于 manifest 所在目录拼接）
    manifest = {
        "version": version,
        "url": ascii_name,
        "sha256": sha,
        "release_notes": parse_release_notes(),
    }
    manifest_path = OUT_DIR / "manifest.json"
    manifest_path.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    print(f"      版本 {version}  sha256 {sha}")
    print(f"[2/3] 已生成 {manifest_path.name}")
    return exe_path, manifest_path


def upload(exe_path: Path, manifest_path: Path):
    """用 pscp 上传 exe 和 manifest 到服务器。"""
    pscp = shutil.which("pscp")
    if not pscp:
        raise SystemExit("找不到 pscp.exe，请确认 PuTTY 已安装并在 PATH 中（D:\\PuTTY）")

    remote = f"{SERVER_USER}@{SERVER_HOST}:{SERVER_UPDATE_DIR}/"
    print(f"[3/3] 上传到 {SERVER_HOST}:{SERVER_UPDATE_DIR}/ ...")
    for local in (exe_path, manifest_path):
        cmd = [
            pscp,
            "-pw", SERVER_PASS,
            "-batch",                       # 不交互（避免卡在主机密钥确认）
            str(local),
            remote,
        ]
        print(f"      pscp {local.name} ...")
        r = subprocess.run(cmd, capture_output=True, text=True)
        if r.returncode != 0:
            print(f"      [失败] {r.stderr.strip() or r.stdout.strip()}")
            print("      （首次连接需先确认主机指纹，可手动跑一次 pscp 交互确认）")
            raise SystemExit("上传失败")
    print("      上传完成。")


def main():
    upload_flag = "--upload" in sys.argv
    version = read_version()
    print(f"当前版本：{version}\n")

    exe_path, manifest_path = build_asset(version)

    if upload_flag:
        upload(exe_path, manifest_path)

    print("\n完成。产物在 release_pkg/ 目录：")
    print(f"  - {exe_path.name}  （客户端将重命名为 小掌柜v{version}.exe）")
    print(f"  - manifest.json")
    if not upload_flag:
        print("\n提示：加 --upload 参数可自动上传到服务器。")


if __name__ == "__main__":
    main()

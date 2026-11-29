# 训练专属 OCR 识别模型（PaddleOCR）

目标是微调 PP-OCRv4 的中文识别模型（rec），让它专门擅长识别注单文本：数字、金额、
玩法词、生肖、符号。训练完成后导出 ONNX，由程序离线调用；模型缺失时仍回退 Windows OCR。

> **当前状态**：程序的 PaddleOCR 推理已经接好（`src/paddle_ocr.rs`）。还没有专属模型时，
> 放入官方 PP-OCRv4 det/rec + 本程序导出的小字典即可运行——程序会用内嵌官方字典做
> 映射，只允许输出小字典里的字。专属模型训练好后替换 `rec.onnx` 即可切到直连模式。

> **本项目采用方案 B（本程序导出的限定小字典）**：先用官方模型 + 约束解码跑起来，
> 收集到 1000 行以上样本后再微调专属 rec，替换 `rec.onnx` 自动切到直连模式。
> 数据量参考官方微调文档：不换字典约 5000 行；换自定义小字典会重建分类头，
> 建议样本更多一些（目标 5000 行），从 1000 行起步先跑通全流程。

## 目录约定

```
training/
  README.md               本说明
  prepare_rec_dataset.py  整理标注 → 训练格式 + 检查字典覆盖
  train_data/             由脚本生成（不提交）
  output/                 训练输出（不提交）
  pretrain_models/        预训练模型（不提交）
  inference/              导出目录（不提交）
```

## 1. 收集行样本

识别模型是**单行**模型：一张图只能有一行文字。

- 数量：起步 1000 行，目标 5000 行以上。
- 与最终使用环境一致：同一部手机 / 微信字号 / 深浅色主题 / 缩放比例。
- 每行单独裁剪，左右留 2–4px，不要切掉字的边缘；建议图片高 ≥ 32px。
- 覆盖所有玩法词、12 生肖、金额写法（10 / 100 / 1,000）、空格与换行形式、赔率、
  颜色字、半透明字。
- 混入难样本：低分辨率、压缩、缩小、轻微模糊、彩色背景。
- 不要包含头像、昵称、时间、聊天气泡边缘——除非实际识别时它们也在图里。

没有真实样本时，可以先用系统字体渲染「词库句子」生成合成行图（随机字体、字号、
背景、噪声、模糊），但它只能兜底，真实样本不可替代。

## 2. 标注：PPOCRLabel

PaddleOCR 自带标注工具，支持自动检测预标注，人工改正，导出识别数据集。

```bash
git clone -b v2.8.1 https://github.com/PaddlePaddle/PaddleOCR.git
cd PaddleOCR
pip install -r requirements.txt
python PPOCRLabel/PPOCRLabel.py
```

在 PPOCRLabel 里打开截图 → 自动标注 → 逐行改字 → 导出。导出目录里的
`rec_gt_train.txt` 就是「图片路径 TAB 文本」的识别标注。

## 3. 字典

- **方案 A（不换字典）**：直接用官方 `ppocr/utils/ppocr_keys_v1.txt`。预训练分类头
  不用重建，最稳；输出字符不限，但后处理纠错会按词库收敛。
- **方案 B（字符限定模型，本项目采用）**：用本程序导出的小字典，只能输出词库内的字符。

导出小字典（字符集 = 当前关键词设置 + 生肖 + 数字符号）：

```bash
小掌柜.exe --export-ocr-dict ppocr_keys.txt
```

训练与推理必须使用**同一份字典**；以后改了关键词词表，要重新导出并重新训练。
方案 B 会改变分类头维度，预训练模型的输出层会被重新初始化（日志里出现 shape
不匹配是正常的），因此需要更多样本。程序对这两种情况都能自动识别（见第 7 节）。

## 4. 准备数据集

```bash
python training/prepare_rec_dataset.py \
  --input <PPOCRLabel 导出目录> \
  --out training/train_data \
  --dict ppocr_keys.txt        # 方案 B（本项目）；方案 A 不传 --dict
```

脚本会：

- 汇总 `rec_gt_train.txt` / `rec_gt_val.txt`，校验图片是否存在；
- 报告标签里落在字典外的字符（有的话训练会报错）；
- 9:1 切分训练 / 验证（验证集来自不同截图更可靠，避免同图裁剪泄漏）；
- 输出 `train_data/rec_gt_train.txt`、`train_data/rec_gt_val.txt`。

## 5. 环境与微调

- Python 3.8–3.12；有 NVIDIA 显卡装 `paddlepaddle-gpu`，否则 `paddlepaddle`（2.6.x）。
- 下载训练模型：
  `https://paddleocr.bj.bcebos.com/PP-OCRv4/chinese/ch_PP-OCRv4_rec_train.tar`
  解压到 `training/pretrain_models/`。

在 PaddleOCR 仓库根目录执行（路径按实际调整）：

```bash
python tools/train.py -c configs/rec/PP-OCRv4/ch_PP-OCRv4_rec_hgnet.yml \
  -o Global.pretrained_model=/abs/path/training/pretrain_models/ch_PP-OCRv4_rec_train/best_accuracy \
     Global.save_model_dir=/abs/path/training/output/rec_finetune \
     Global.max_text_length=50 \
     Train.dataset.label_file_list=['/abs/path/training/train_data/rec_gt_train.txt'] \
     Eval.dataset.label_file_list=['/abs/path/training/train_data/rec_gt_val.txt'] \
     Train.loader.batch_size_per_card=32 \
     Eval.loader.batch_size_per_card=32
```

本项目（方案 B）再追加：

```bash
     Global.character_dict_path=/abs/path/training/ppocr_keys.txt
```

要点：

- 单卡、batch 32 时学习率建议 1e-4 ~ 5e-4；数据少就调小（官方从 1e-3 起）。
- 每轮看验证集 `acc`，取 `output/rec_finetune/best_accuracy`。
- 训练机与整理数据的机器保持同一系统（label 里写的是绝对路径；换到 Linux 需改成相对路径）。
- 若加载预训练模型报结构不匹配，换 tar 包里另一个 `.pdparams`（如 `student`）再试。

## 6. 导出 ONNX

```bash
python tools/export_model.py -c configs/rec/PP-OCRv4/ch_PP-OCRv4_rec_hgnet.yml \
  -o Global.pretrained_model=/abs/path/training/output/rec_finetune/best_accuracy \
     Global.save_inference_dir=/abs/path/training/inference/rec

paddle2onnx --model_dir /abs/path/training/inference/rec \
  --model_filename inference.pdmodel --params_filename inference.pdiparams \
  --save_file training/rec.onnx --opset_version 11 --enable_onnx_checker True
```

检测模型直接用官方 `ch_PP-OCRv4_det_infer` 转换的 ONNX（不需要微调）：

```
https://paddleocr.bj.bcebos.com/PP-OCRv4/chinese/ch_PP-OCRv4_det_infer.tar
```

## 7. 程序接入（已实现）

模型目录约定：

```
%LOCALAPPDATA%\WechatViewer\paddleocr\
  det.onnx            官方 PP-OCRv4 det（不需要微调）
  rec.onnx            官方 rec，或用自己的字典微调的 rec
  ppocr_keys.txt      识别字典；缺失时程序按当前关键词自动生成（方案 B）
  onnxruntime.dll     ONNX Runtime 1.19.x（也可以放在 exe 同目录）
```

程序启动识别时检测目录：模型齐全就用 PaddleOCR，缺模型/加载失败自动回退
Windows OCR。推理用 `ort`（`load-dynamic` 动态加载 `onnxruntime.dll`），
不需要 C 编译器，exe 仍是单文件；DLL 是额外的运行库。

### 字典与模型如何匹配

| rec.onnx 输出类别数 | 程序行为 |
| --- | --- |
| 字典字数 + 2（有空格类）或 +1（无空格） | **字典直连**：按字典下标解码，适合用本程序字典微调的专属模型 |
| 6625（官方中文 PP-OCRv4） | **官方模型 + 小字典约束**：内嵌官方字典做类别映射，只允许输出 `ppocr_keys.txt` 里的字 |
| 其他 | 报错并回退 Windows OCR，避免输出乱码 |

因此**现在就可以先用官方 rec + 小字典跑起来**（约束解码）；等专属模型训练好，
把 `rec.onnx` 换成新模型、`ppocr_keys.txt` 保持训练时那份，程序会自动切到
「字典直连」，准确率更高。训练时 `Global.character_dict_path` 必须指向
`--export-ocr-dict` 导出的同一份文件，且 `use_space_char` 与导出时保持一致
（当前导出不含空格，按 `use_space_char=true` 训练即可，类别数 = 字数 + 2）。

### 自检命令

```bash
# 查看模型/字典/DLL 状态和当前解码模式
小掌柜.exe --ocr-status

# 用一张图片直接跑 PaddleOCR（不需要开界面）
小掌柜.exe --ocr-selftest 截图.png

# 识别当前剪贴板图片（与界面「识别图片」同一条路径）
小掌柜.exe --ocr-clipboard

# 改了关键词后重新导出小字典（训练和推理要共用）
小掌柜.exe --export-ocr-dict "%LOCALAPPDATA%\WechatViewer\paddleocr\ppocr_keys.txt"
```

> 约束解码会**丢弃小字典之外的字**（例如昵称里的生僻字）。这是刻意的：
> 注单解析只关心玩法词、生肖、数字和金额。如果昵称也需要保留，改用官方字典
> （把 `ppocr_keys.txt` 换成官方 `ppocr_keys_v1.txt`），或等专属模型后用直连模式。

第三方组件（均不随仓库提交）：

- ONNX Runtime 1.19.x：Microsoft，MIT；
- PP-OCRv4 检测/识别模型：PaddlePaddle，Apache-2.0；
- 官方中文字典 `ppocr_keys_v1.txt`：PaddleOCR，Apache-2.0（已内嵌为
  `assets/ppocr_keys_official.txt`，仅用于把模型类别映射到小字典）。

## 8. 常见问题

- **标签含字典外字符**：训练直接报错；先用 `prepare_rec_dataset.py` 检查。
- **验证 acc 很高但实测差**：训练/验证来自同一张截图的行会泄漏，按截图切分。
- **过拟合**：真实样本太少时，混入合成数据和通用中文数据，或减小学习率、早停。
- **空间识别**：标签里有空格时，配置需要 `Global.use_space_char=true`（默认已开）。

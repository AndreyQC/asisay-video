#!/usr/bin/env pwsh
# Скачать модели OCR для asisay-video (REQ-00005).
#
# Модели локальные: пайплайн работает офлайн (REQ-00011), путь к каталогу —
# в конфигурации (ASISAY_OCR_MODELS, по умолчанию models/ocr).
#
# Использование:
#   pwsh scripts/fetch_ocr_models.ps1
#   pwsh scripts/fetch_ocr_models.ps1 -Dir C:\models\ocr

param(
    [string]$Dir = "models\ocr"
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$models = @(
    @{
        name = 'ppocrv5_mobile_det.onnx'
        url  = 'https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det_onnx/resolve/main/inference.onnx'
        what = 'детекция текстовых блоков (DBNet)'
    },
    @{
        name = 'ppocrv5_cyrillic_rec.onnx'
        url  = 'https://huggingface.co/PaddlePaddle/cyrillic_PP-OCRv5_mobile_rec_onnx/resolve/main/inference.onnx'
        what = 'распознавание текста (CTC), кириллица'
    },
    @{
        name = 'ppocrv5_cyrillic_dict.txt'
        url  = 'https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/main/ppocr/utils/dict/ppocrv5_cyrillic_dict.txt'
        what = 'словарь символов'
    }
)

$target = if ([System.IO.Path]::IsPathRooted($Dir)) { $Dir } else { Join-Path (Get-Location) $Dir }
New-Item -ItemType Directory -Force -Path $target | Out-Null
Write-Host "Каталог моделей: $target"

foreach ($model in $models) {
    $path = Join-Path $target $model.name
    if (Test-Path $path) {
        $size = [math]::Round((Get-Item $path).Length / 1MB, 2)
        Write-Host ("  {0} — уже есть ({1} МБ)" -f $model.name, $size)
        continue
    }
    Write-Host ("  {0} — скачиваю ({1})" -f $model.name, $model.what)
    Invoke-WebRequest -Uri $model.url -OutFile $path -UseBasicParsing -TimeoutSec 600
    $size = [math]::Round((Get-Item $path).Length / 1MB, 2)
    Write-Host ("  {0} — готово ({1} МБ)" -f $model.name, $size)
}

Write-Host "Модели на месте. Путь задаётся переменной ASISAY_OCR_MODELS."

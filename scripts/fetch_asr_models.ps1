#!/usr/bin/env pwsh
# Скачать модели ASR/диаризации и нативную библиотеку sherpa-onnx
# для asisay-video (REQ-00006, REQ-00010).
#
# Модели локальные: пайплайн работает офлайн (REQ-00011), путь к каталогу —
# в конфигурации (ASISAY_ASR_MODELS, по умолчанию models/asr).
#
# Нативная библиотека (статическая, win-x64) качается отдельно: сборщик
# крейта sherpa-onnx-sys тоже умеет её скачать, но через rustls, который
# не доверяет корпоративному корневому сертификату. Скачанный заранее архив
# подкладывается через SHERPA_ONNX_ARCHIVE_DIR.
#
# Использование:
#   pwsh scripts/fetch_asr_models.ps1
#   pwsh scripts/fetch_asr_models.ps1 -Dir C:\models\asr -SkipNative

param(
    [string]$Dir = "models\asr",
    [string]$CacheDir = ".cache\sherpa-onnx",
    [switch]$SkipNative
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$SherpaVersion = '2.0.3'
$AsrModelsRelease = 'asr-models'
$SpeakerModelsRelease = 'speaker-recongition-models'

# Файлы, которые качаются как есть.
$files = @(
    @{
        name = 'silero_vad.onnx'
        url  = "https://github.com/k2-fsa/sherpa-onnx/releases/download/$AsrModelsRelease/silero_vad.onnx"
        what = 'VAD silero — детектор речи (REQ-00006: VAD обязателен)'
    },
    @{
        name = '3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx'
        url  = "https://github.com/k2-fsa/sherpa-onnx/releases/download/$SpeakerModelsRelease/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx"
        what = 'эмбеддинги спикера — 3D-Speaker CAM++ (REQ-00010)'
    }
)

# Архивы, которые распаковываются.
$archives = @(
    @{
        name = 'sherpa-onnx-whisper-turbo.tar.bz2'
        url  = "https://github.com/k2-fsa/sherpa-onnx/releases/download/$AsrModelsRelease/sherpa-onnx-whisper-turbo.tar.bz2"
        what = 'Whisper large-v3-turbo (encoder + decoder + tokens)'
    }
)

function Get-Target([string]$path) {
    if ([System.IO.Path]::IsPathRooted($path)) { return $path }
    return (Join-Path (Get-Location) $path)
}

function Invoke-Download([string]$url, [string]$path) {
    # curl.exe — надёжнее Invoke-WebRequest для релизов GitHub:
    # он использует системное хранилище корневых сертификатов.
    Write-Host ("  скачиваю {0}" -f (Split-Path -Leaf $path))
    & curl.exe -sS -L --fail --retry 3 --max-time 3600 -o $path $url
    if ($LASTEXITCODE -ne 0) {
        throw "Не удалось скачать $url (код $LASTEXITCODE)"
    }
}

$target = Get-Target $Dir
New-Item -ItemType Directory -Force -Path $target | Out-Null
Write-Host "Каталог моделей: $target"

foreach ($model in $files) {
    $path = Join-Path $target $model.name
    if (Test-Path $path) {
        $size = [math]::Round((Get-Item $path).Length / 1MB, 2)
        Write-Host ("  {0} — уже есть ({1} МБ)" -f $model.name, $size)
        continue
    }
    Write-Host ("  {0} — {1}" -f $model.name, $model.what)
    Invoke-Download $model.url $path
    $size = [math]::Round((Get-Item $path).Length / 1MB, 2)
    Write-Host ("  {0} — готово ({1} МБ)" -f $model.name, $size)
}

foreach ($archive in $archives) {
    $dir = Join-Path $target ($archive.name -replace '\.tar\.bz2$', '')
    if (Test-Path $dir) {
        Write-Host ("  {0} — уже распаковано" -f $archive.name)
        continue
    }
    Write-Host ("  {0} — {1}" -f $archive.name, $archive.what)
    $tmp = Join-Path $target $archive.name
    Invoke-Download $archive.url $tmp
    $size = [math]::Round((Get-Item $tmp).Length / 1MB, 2)
    Write-Host ("  скачано {0} МБ, распаковываю" -f $size)
    & tar.exe -xjf $tmp -C $target
    if ($LASTEXITCODE -ne 0) {
        throw "Не удалось распаковать $tmp (код $LASTEXITCODE)"
    }
    Write-Host ("  распаковано в {0} (архив оставлен — удалить вручную)" -f $dir)
}

if (-not $SkipNative) {
    # Нативная библиотека sherpa-onnx: общая (DLL). Статическая не годится —
    # она тянет вторую копию ONNX Runtime и конфликтует с ort из OCR-крейта
    # при линковке. Нужна сборщику крейта (SHERPA_ONNX_ARCHIVE_DIR).
    $cache = Get-Target $CacheDir
    New-Item -ItemType Directory -Force -Path $cache | Out-Null
    $archiveName = "sherpa-onnx-v$SherpaVersion-win-x64-shared-MT-Release-lib.tar.bz2"
    $path = Join-Path $cache $archiveName
    if (Test-Path $path) {
        Write-Host ("  {0} — уже есть" -f $archiveName)
    } else {
        Write-Host ("  {0} — нативная библиотека sherpa-onnx (DLL)" -f $archiveName)
        Invoke-Download "https://github.com/k2-fsa/sherpa-onnx/releases/download/v$SherpaVersion/$archiveName" $path
        $size = [math]::Round((Get-Item $path).Length / 1MB, 2)
        Write-Host ("  готово ({0} МБ)" -f $size)
    }
    Write-Host ""
    Write-Host "Переменные для сборки:"
    Write-Host ("  `$env:SHERPA_ONNX_ARCHIVE_DIR = '{0}'" -f $cache)
}

Write-Host ""
Write-Host "Модели на месте. Путь задаётся переменной ASISAY_ASR_MODELS."

# asisay-video — код прототипа

Репозиторий кода прототипа **asisay-video** — компактное, поисковое
представление видеозаписи (из записи на 49 минут получается ~30 000 токенов
текста, где каждое утверждение проверяемо таймкодом и кадром).

**Это миньон-репозиторий:** собственного харнеса здесь нет, работа ведётся
сессиями мастер-харнесов. Истина по задачам (планы, диалоги, результаты) —
в мастере `personal-tasks`, трек `asisay_video`; здесь лежат только следы
работы и сам код.

- Карта мастеров: [harness_docs/MINION.md](harness_docs/MINION.md)
- Правила агента: [AGENTS.md](AGENTS.md)

## Требования

Требования живут в мастере: [индекс требований
asisay-video](harness-ulid:01M8BX6YDHDVHG7HKYSXBYSJGX@personal-tasks) —
12 пунктов, все `approved` (утверждены владельцем 27.11).

Handoff для новой сессии по реализации — в мастере:
[handoff_impl_asisay-video.md](harness-ulid:01M8GWD76PFCZJV4V0FD2TQKKX@personal-tasks).

Ключевые из них: CLI (REQ-00001), UI (REQ-00002), Rust + Tauri и два
бинарника (REQ-00003), детект сцен (REQ-00004), кадры + OCR (REQ-00005),
транскрипция (REQ-00006), join и представление (REQ-00007), поиск
(REQ-00008), пересобираемость (REQ-00009), диаризация (REQ-00010), офлайн
(REQ-00011), правка сцен в UI (REQ-00012).

**Код пишется только по `approved`-требованиям** (конвенция
[REQUIREMENT_CONVENTION.md](harness-ulid:01M7Q3EX6YFPYGGSD87TNFTVQB@personal-tasks)
§8); в задаче реализации и в MR обязательна ссылка на REQ.

## Модели OCR

Пайплайн работает офлайн (REQ-00011): модели лежат локально, путь задаётся
переменной `ASISAY_OCR_MODELS` (по умолчанию `models/ocr`). Скачать:

```powershell
pwsh scripts/fetch_ocr_models.ps1
```

Модели — PP-OCRv5 (PaddlePaddle, Apache-2.0): детекция `ppocrv5_mobile_det`
и распознавание `cyrillic_PP-OCRv5_mobile_rec` — кириллическая, в
китайских моделях (`ch_*`) русского текста нет.

## Планируемая структура

```
asisay-video/
├── Cargo.toml          # workspace: crates/*, apps/*
├── crates/
│   ├── core/           # ядро: декод, детект, кадры, OCR, ASR, join, индекс
│   ├── cli/            # бинарник CLI (headless)
│   └── format/         # форматы артефактов
├── scripts/            # служебные скрипты (скачивание моделей)
└── apps/
    └── ui/             # бинарник Tauri (src-tauri/)
```

Подробнее — в архитектуре мастера: [карта
раздела](harness-ulid:01M8EJGGATDW6WDDMZQZDEB4BD@personal-tasks),
[пайплайн](harness-ulid:01M8EJGJRM2YPW64VGQY760DEM@personal-tasks).
Приёмка и эталон — [тестирование
master](harness-ulid:01M8EJH0JECMXNPSF5HFNASFSQ@personal-tasks).

## Статус

- 27.11 — репозиторий заведён, оформлен миньоном; код ещё не написан.
- 28.11 — подключён remote `https://github.com/AndreyQC/asisay-video`
  (`origin`, ветка `dev`); заведена задача реализации `20261128_558`
  (план — в мастере, стаб — здесь).
- 28.11 — **инкремент 1: каркас workspace** — `crates/format` (форматы
  артефактов и таймкоды), `crates/core` (этапы пайплайна и заглушки слоёв),
  `crates/cli` (бинарник `asisay-video`: `run`, `search`, `stages`,
  `version`, `help`). `cargo build` и `cargo test` (13 тестов) — зелёные.
  Следующий шаг — `apps/ui` (Tauri) и реализация слоёв по очереди.
- 28.11 — **инкремент 2: детект сцен** (REQ-00004) — декод FFmpeg, маска
  различия, эрозия, крупные компоненты, гистерезис по времени, отсечение
  прокрутки. Эталон: 121 сцена за 40 с.
- 28.11 — **инкремент 3: кадры + OCR** (REQ-00005) — извлечение кадра сцены
  в полном разрешении, апскейл 3× (`lanczos`), бинаризация локальным
  адаптивным порогом Сауволы (ширина переходной зоны подобрана замером
  качества OCR), инверсия тёмных тем; OCR — `paddleocr_rs_onnx` с
  кириллической моделью PP-OCRv5, текст пишется в `scenes.jsonl`.

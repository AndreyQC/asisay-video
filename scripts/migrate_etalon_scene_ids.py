#!/usr/bin/env python3
"""Перевод эталонных снапшотов на идентификацию сцен в миллисекундах.

Смена схемы идентификации (REQ-00020): идентификатор сцены — начало сцены
в миллисекундах от начала записи, имена кадров привязаны к нему, опорные
кадры детектора хранятся по идентификатору сцены.

Скрипт правит артефакты эталона детерминированно: содержимое сцен (OCR,
реплики, хеши кадров) не меняется — меняются только идентификаторы, имена
файлов кадров и формат опорных кадров. Полный перепрогон пайплайна даёт тот
же результат, но требует исходной записи, которой на машине правки эталона
может не быть.

Запуск:

    python scripts/migrate_etalon_scene_ids.py [КАТАЛОГ ...]

По умолчанию правятся оба эталона рядом с этим скриптом.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DEFAULT_TARGETS = [
    REPO / "crates" / "core" / "tests" / "etalon" / "seg5m",
    REPO / "crates" / "core" / "tests" / "etalon" / "full49",
]

# Порядок полей — как в записи сцены (`asisay_video_format::Scene`).
SCENE_FIELDS = [
    "scene_id",
    "t_start",
    "t_end",
    "t_start_ms",
    "t_end_ms",
    "frame",
    "ocr_text",
    "visual_desc",
    "utterances",
    "motion",
    "hash",
    "roi",
    "ocr_regions",
    "ocr_blocks",
    "frame_color",
    "disabled",
]


def timecode_ms(value: str) -> int:
    """Таймкод `ЧЧ:ММ:СС.мс` в миллисекунды."""
    hours, minutes, seconds = value.split(":")
    return round(float(hours) * 3600_000 + float(minutes) * 60_000 + float(seconds) * 1000)


def frame_name(scene_id: int) -> str:
    """Имя кадра сцены — по идентификатору."""
    return f"frames/s{scene_id:09d}.png"


def pipeline_version() -> str:
    """Версия пайплайна из рабочего `Cargo.toml`."""
    for line in (REPO / "Cargo.toml").read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if stripped.startswith("version"):
            return stripped.split("=", 1)[1].strip().strip('"')
    return "0.1.0"


def migrate_scenes(path: Path) -> int:
    """Переписать `scenes.jsonl`: идентификаторы, имена кадров, числовые границы."""
    lines = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        if not raw.strip():
            continue
        scene = json.loads(raw)
        start_ms = timecode_ms(scene["t_start"])
        end_ms = timecode_ms(scene["t_end"])
        scene["scene_id"] = start_ms
        scene["t_start_ms"] = start_ms
        scene["t_end_ms"] = end_ms
        scene["frame"] = frame_name(start_ms)
        scene.setdefault("roi", None)
        scene.setdefault("ocr_regions", [])
        scene.setdefault("ocr_blocks", [])
        scene.setdefault("frame_color", None)
        scene.setdefault("disabled", False)
        ordered = {key: scene[key] for key in SCENE_FIELDS}
        lines.append(json.dumps(ordered, ensure_ascii=False, separators=(",", ":")))
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return len(lines)


def migrate_meta(path: Path, version: str) -> None:
    """Переписать `meta.json`: опорные кадры — по идентификатору сцены."""
    meta = json.loads(path.read_text(encoding="utf-8"))
    params = meta.setdefault("params", {})

    raw = params.get("detect.reference_indices")
    if isinstance(raw, str) and raw.strip().startswith("["):
        # Старый формат: массив по позиции сцены. Идентификатор сцены —
        # её начало в миллисекундах, поэтому позиция превращается в ключ.
        values = json.loads(raw)
        ids = [
            timecode_ms(json.loads(line)["t_start"])
            for line in (path.parent / "scenes.jsonl")
            .read_text(encoding="utf-8")
            .splitlines()
            if line.strip()
        ]
        mapping = {str(scene_id): index for scene_id, index in zip(ids, values)}
        params["detect.reference_indices"] = json.dumps(
            mapping, ensure_ascii=False, separators=(",", ":")
        )

    meta["pipeline_version"] = version
    path.write_text(
        json.dumps(meta, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )


def migrate(target: Path, version: str) -> None:
    scenes = target / "scenes.jsonl"
    meta = target / "meta.json"
    if not scenes.exists() or not meta.exists():
        print(f"пропущено (нет артефактов): {target}")
        return
    count = migrate_scenes(scenes)
    migrate_meta(meta, version)
    print(f"переведён: {target} — сцен {count}")


def main(argv: list[str]) -> int:
    version = pipeline_version()
    targets = [Path(item) for item in argv[1:]] if len(argv) > 1 else DEFAULT_TARGETS
    for target in targets:
        migrate(target, version)
    print(f"версия пайплайна в метаданных: {version}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))

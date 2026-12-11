#!/usr/bin/env python3
"""Генерация иконок приложения asisay-video.

Иконки нужны Tauri: на Windows `icon.ico` встраивается ресурсом в .exe.
Скрипт не требует внешних библиотек — PNG пишется напрямую (zlib + struct),
ICO собирается из PNG-иконок.

Иконки кладутся в `src-tauri/icons` — каталог, который читает Tauri-бандл
(список `bundle.icon` в `src-tauri/tauri.conf.json`).

Запуск:  python scripts/gen_icons.py
"""

import json
import struct
import zlib
from pathlib import Path

# Иконки читает Tauri-бандл: пути из bundle.icon в src-tauri/tauri.conf.json
# считаются от src-tauri/, то есть фактический каталог — src-tauri/icons.
OUT = Path(__file__).resolve().parent.parent / "src-tauri" / "icons"
TAURI_CONF = OUT.parent / "tauri.conf.json"

BG = (17, 24, 39)        # тёмный фон
FG = (96, 165, 250)      # синий акцент
WHITE = (241, 245, 249)  # белый


def png(width: int, height: int, pixels: bytes) -> bytes:
    """Собрать PNG из RGBA-строк."""
    raw = b"".join(b"\x00" + pixels[y * width * 4:(y + 1) * width * 4] for y in range(height))

    def chunk(tag: bytes, data: bytes) -> bytes:
        body = tag + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    header = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def draw(size: int) -> bytes:
    """Иконка: рамка экрана и три строки текста (представление записи)."""
    rows = []
    margin = max(1, size // 8)
    inner = size - 2 * margin
    line_h = max(1, inner // 8)
    gap = max(1, inner // 10)

    for y in range(size):
        row = bytearray()
        for x in range(size):
            color = BG
            # Рамка окна.
            if margin <= x < size - margin and margin <= y < size - margin:
                on_border = (
                    x in (margin, size - margin - 1)
                    or y in (margin, size - margin - 1)
                )
                if on_border:
                    color = FG
                else:
                    # Строки текста внутри окна.
                    top = margin + gap
                    for index in range(3):
                        line_top = top + index * (line_h + gap)
                        line_bottom = line_top + line_h
                        width = inner - 2 * gap - index * (inner // 8)
                        left = margin + gap
                        if (
                            line_top <= y < line_bottom
                            and left <= x < left + max(1, width)
                        ):
                            color = WHITE
                            break
            row += bytes((color[0], color[1], color[2], 255))
        rows.append(bytes(row))
    return b"".join(rows)


def ico(images: list[tuple[int, bytes]]) -> bytes:
    """Собрать ICO из PNG-иконок (Vista+ понимает PNG внутри ICO)."""
    header = struct.pack("<HHH", 0, 1, len(images))
    offset = 6 + 16 * len(images)
    entries = b""
    payloads = b""
    for size, data in images:
        dimension = 0 if size >= 256 else size
        entries += struct.pack(
            "<BBBBHHII",
            dimension,
            dimension,
            0,
            0,
            1,
            32,
            len(data),
            offset,
        )
        payloads += data
        offset += len(data)
    return header + entries + payloads


def bundle_icons() -> list[str]:
    """Иконки, перечисленные в bundle.icon конфига Tauri."""
    if not TAURI_CONF.exists():
        return []
    conf = json.loads(TAURI_CONF.read_text(encoding="utf-8"))
    return list(conf.get("bundle", {}).get("icon", []))


def main() -> None:
    OUT.mkdir(parents=True, exist_ok=True)

    sizes = {32: "32x32.png", 128: "128x128.png", 256: "128x128@2x.png"}
    rendered: dict[int, bytes] = {}
    for size, name in sizes.items():
        data = png(size, size, draw(size))
        (OUT / name).write_bytes(data)
        rendered[size] = data
        print(f"записан {name} ({size}×{size})")

    ico_data = ico([(s, rendered[s]) for s in (32, 128, 256)])
    (OUT / "icon.ico").write_bytes(ico_data)
    print("записан icon.ico")

    missing = [name for name in bundle_icons() if not (OUT.parent / name).exists()]
    if missing:
        raise SystemExit(
            f"в bundle.icon есть иконки, которых нет в {OUT}: {', '.join(missing)}"
        )
    print(f"каталог {OUT} соответствует bundle.icon")


if __name__ == "__main__":
    main()

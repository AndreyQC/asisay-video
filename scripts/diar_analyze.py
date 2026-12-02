#!/usr/bin/env python3
"""Офлайн-разбор кластеризации диаризации (задача 20261129_653).

Читает дамп эмбеддингов окон (`asisay-video run --dump-embeddings`) и считает
разделение голосов без повторного прогона ASR: порог, отсечение выбросов и
другие гипотезы проверяются за секунды вместо 20–25 минут прогона.

Алгоритм кластеризации — зеркало `crates/core/src/asr/speaker.rs`:
агломеративное слияние пары кластеров с максимальным косинусом сумм
векторов, пока сходство не ниже порога. Лимит спикеров применяется ПОСЛЕ
кластеризации: пока спикеров больше лимита, самый малый кластер поглощается
ближайшим по сходству (задача 20261129_653 — раньше лимит участвовал в самом
слиянии, и длинная запись схлопывалась в один голос).

Зеркало повторяет АЛГОРИТМ, но не обязано совпадать с Rust до спикера: код
копит суммы векторов в f32, зеркало — в f64, а агломеративное слияние
расходится при почти равных парах-кандидатах. Зеркало годится для перебора
гипотез (порог, отсечение выбросов); итоговые числа — по примеру
`crates/core/examples/diar_from_dump.rs`, который считает настоящим кодом.

    python scripts/diar_analyze.py stats   <dump.json>
    python scripts/diar_analyze.py sweep   <dump.json> [--from 0.30 --to 0.80 --step 0.01]
    python scripts/diar_analyze.py filter  <dump.json> --cutoff 0.35
    python scripts/diar_analyze.py chunks  <dump.json> [--compare transcript.json]
    python scripts/diar_analyze.py clusters <dump.json>
"""

from __future__ import annotations

import argparse
import json
import sys
from collections import Counter

import numpy as np


def load(path: str) -> dict:
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)


def vectors(dump: dict) -> tuple[np.ndarray, list[int], list[int]]:
    """Матрица эмбеддингов, индексы окон и индексы кусков."""
    rows, window_index, chunk_index = [], [], []
    for window in dump["windows"]:
        vec = window.get("vec")
        if not vec:
            continue
        rows.append(vec)
        window_index.append(window["i"])
        chunk_index.append(window["chunk"])
    if not rows:
        return np.zeros((0, 0), dtype=np.float32), [], []
    return np.asarray(rows, dtype=np.float32), window_index, chunk_index


def cosine(a: np.ndarray, b: np.ndarray) -> float:
    denom = float(np.linalg.norm(a) * np.linalg.norm(b))
    if denom == 0.0:
        return 0.0
    return float(np.dot(a, b) / denom)


def cluster(matrix: np.ndarray, threshold: float) -> tuple[np.ndarray, np.ndarray, list[int]]:
    """Метки кластеров для каждого вектора (зеркало `cluster()` в Rust).

    Слияние — только по порогу сходства. Возвращает метки, суммы векторов
    кластеров и список живых кластеров.
    """
    count = matrix.shape[0]
    if count == 0:
        return np.zeros(0, dtype=int), np.zeros((0, 0)), []

    sums = matrix.astype(np.float64).copy()
    owner_cluster = np.arange(count)
    alive = np.arange(count)

    while alive.size > 1:
        live = sums[alive]
        norms = np.linalg.norm(live, axis=1)
        norms[norms == 0.0] = 1.0
        normalized = live / norms[:, None]
        gram = normalized @ normalized.T
        np.fill_diagonal(gram, -2.0)
        flat = int(np.argmax(gram))
        left_pos, right_pos = divmod(flat, alive.size)
        left = int(alive[left_pos])
        right = int(alive[right_pos])
        score = float(gram[left_pos, right_pos])

        if score < threshold:
            break

        sums[left] += sums[right]
        owner_cluster[owner_cluster == right] = left
        alive = alive[alive != right]

    return owner_cluster, sums, [int(cluster) for cluster in alive]


def limit_speakers(matrix: np.ndarray, labels: np.ndarray, sums: np.ndarray,
                   alive: list[int], max_speakers: int) -> np.ndarray:
    """Ограничить число спикеров после кластеризации (зеркало `limit_speakers`).

    Пока спикеров больше лимита, самый малый кластер поглощается ближайшим
    к нему по косинусу сумм векторов.
    """
    limit = max(1, max_speakers)
    sizes = {cluster: 0 for cluster in alive}
    for label in labels:
        cluster = int(label)
        if cluster in sizes:
            sizes[cluster] += 1

    alive = list(alive)
    while len(alive) > limit:
        smallest = min(alive, key=lambda cluster: sizes[cluster])
        best: tuple[float, int] | None = None
        for other in alive:
            if other == smallest:
                continue
            score = cosine(sums[smallest], sums[other])
            if best is None or score > best[0]:
                best = (score, other)
        if best is None:
            break
        target = best[1]
        labels[labels == smallest] = target
        sums[target] = sums[target] + sums[smallest]
        sizes[target] += sizes[smallest]
        alive.remove(smallest)

    return labels


def speaker_labels(chunk_index: list[int], labels: np.ndarray,
                   chunk_count: int) -> list[str]:
    """Спикер куска — большинство голосов его окон (зеркало `speakers_by_chunk`)."""
    votes: list[Counter] = [Counter() for _ in range(chunk_count)]
    for chunk, label in zip(chunk_index, labels):
        votes[chunk][int(label)] += 1

    numbers: dict[int, int] = {}
    speakers: list[str] = []
    for counts in votes:
        if not counts:
            speakers.append("S1")
            continue
        cluster = max(counts.items(), key=lambda item: item[1])[0]
        if cluster not in numbers:
            numbers[cluster] = len(numbers)
        speakers.append(f"S{numbers[cluster] + 1}")
    return speakers


def split(matrix: np.ndarray, chunk_index: list[int], threshold: float,
          max_speakers: int, chunk_count: int):
    """Полный расчёт разделения: кластеризация → лимит → спикеры кусков."""
    labels, sums, alive = cluster(matrix, threshold)
    labels = limit_speakers(matrix, labels, sums, alive, max_speakers)
    speakers = speaker_labels(chunk_index, labels, chunk_count)
    return labels, speakers


def report(dump: dict, matrix: np.ndarray, chunk_index: list[int], threshold: float,
           max_speakers: int, label: str) -> list[str]:
    chunk_count = len(dump["chunks"])
    labels, speakers = split(matrix, chunk_index, threshold, max_speakers, chunk_count)
    counts = Counter(speakers)
    print(f"\n=== {label}")
    print(f"  окон: {matrix.shape[0]}, порог: {threshold}, лимит спикеров: {max_speakers}")
    print(f"  спикеров: {len(counts)}")
    print("  реплик по спикерам:",
          ", ".join(f"{name}={count}" for name, count in sorted(counts.items())))
    biggest = counts.most_common(1)[0][1] if counts else 0
    if chunk_count:
        share = biggest / chunk_count * 100
        flag = "  <-- СХЛОПЫВАНИЕ" if share >= 90 else ""
        print(f"  доля главного спикера: {share:.1f}%{flag}")
    return speakers


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=["stats", "sweep", "filter", "chunks", "clusters"])
    parser.add_argument("dump")
    parser.add_argument("--from", dest="start", type=float, default=0.30)
    parser.add_argument("--to", dest="end", type=float, default=0.80)
    parser.add_argument("--step", type=float, default=0.01)
    parser.add_argument("--threshold", type=float, default=None)
    parser.add_argument("--cutoff", type=float, default=0.0,
                        help="порог сходства для отсечения окон-выбросов")
    parser.add_argument("--max-speakers", type=int, default=None)
    parser.add_argument("--compare", default="", help="transcript.json для сверки")
    args = parser.parse_args(argv)

    dump = load(args.dump)
    matrix, window_index, chunk_index = vectors(dump)
    if matrix.size == 0:
        print("в дампе нет эмбеддингов")
        return 1

    params = dump.get("params", {})
    threshold = args.threshold if args.threshold is not None else params.get("threshold", 0.45)
    max_speakers = args.max_speakers if args.max_speakers is not None else params.get(
        "max_speakers", 8)

    if args.command == "stats":
        norms = np.linalg.norm(matrix, axis=1)
        print(f"окон: {matrix.shape[0]}, размерность: {matrix.shape[1]}, "
              f"кусков: {len(dump['chunks'])}")
        print(f"норма вектора: min={norms.min():.4f}, max={norms.max():.4f}, "
              f"mean={norms.mean():.4f}")
        sample = matrix[:400]
        normed = sample / np.maximum(np.linalg.norm(sample, axis=1, keepdims=True), 1e-9)
        gram = normed @ normed.T
        np.fill_diagonal(gram, -2.0)
        pairs = gram[np.triu_indices(len(gram), k=1)]
        percentiles = [50, 75, 90, 95, 99]
        print("косинус между окнами (первые 400):")
        print("  " + ", ".join(f"p{p}={np.percentile(pairs, p):.3f}" for p in percentiles))
        print(f"  max={pairs.max():.3f}, доля выше 0.5: {(pairs > 0.5).mean() * 100:.1f}%")
        report(dump, matrix, chunk_index, threshold, max_speakers, "текущие параметры")
        return 0

    if args.command == "sweep":
        step = args.step if args.step > 0 else 0.01
        value = args.start
        while value <= args.end + 1e-9:
            labels, speakers = split(matrix, chunk_index, value, max_speakers,
                                     len(dump["chunks"]))
            counts = Counter(speakers)
            biggest = counts.most_common(1)[0][1] if counts else 0
            share = biggest / max(1, len(dump["chunks"])) * 100
            print(f"порог {value:.2f}: спикеров {len(counts)}, "
                  f"главный {share:5.1f}%, "
                  f"реплики {dict(sorted(counts.items()))}")
            value += step
        return 0

    if args.command == "filter":
        norms = np.linalg.norm(matrix, axis=1)
        normed = matrix / np.maximum(norms[:, None], 1e-9)
        gram = normed @ normed.T
        np.fill_diagonal(gram, -2.0)
        best = gram.max(axis=1)
        keep = best >= args.cutoff
        print(f"окон: {matrix.shape[0]}, выбросов отброшено: {int((~keep).sum())} "
              f"(макс. сходство < {args.cutoff})")
        filtered = matrix[keep]
        filtered_chunks = [chunk for chunk, k in zip(chunk_index, keep) if k]
        report(dump, filtered, filtered_chunks, threshold, max_speakers,
               f"с отсечением выбросов < {args.cutoff}")
        return 0

    if args.command == "chunks":
        speakers = report(dump, matrix, chunk_index, threshold, max_speakers,
                          "разделение по дампу")
        for index, (chunk, speaker) in enumerate(zip(dump["chunks"], speakers)):
            if index >= 20:
                print("  …")
                break
            print(f"  кусок {index}: {chunk['t_start']}–{chunk['t_end']} → {speaker}")
        if args.compare:
            with open(args.compare, encoding="utf-8") as fh:
                transcript = json.load(fh)
            same = sum(
                1 for utterance, speaker in zip(transcript["utterances"], speakers)
                if utterance["speaker"] == speaker
            )
            print(f"\nсверка с {args.compare}: совпало {same} из "
                  f"{len(transcript['utterances'])} реплик")
        return 0

    if args.command == "clusters":
        labels, sums, alive = cluster(matrix, threshold)
        labels = limit_speakers(matrix, labels, sums, alive, max_speakers)
        speakers = speaker_labels(chunk_index, labels, len(dump["chunks"]))
        reps = Counter(speakers)
        # Победитель каждого куска — кластер, по которому счётчик спикера и ведётся.
        winner_of_chunk: list[int | None] = []
        votes: list[Counter] = [Counter() for _ in range(len(dump["chunks"]))]
        for chunk, label in zip(chunk_index, labels):
            votes[chunk][int(label)] += 1
        for counts in votes:
            winner_of_chunk.append(
                max(counts.items(), key=lambda item: item[1])[0] if counts else None
            )
        cluster_of_speaker: dict[str, int] = {}
        for name, winner in zip(speakers, winner_of_chunk):
            if winner is not None:
                cluster_of_speaker.setdefault(name, winner)
        # Сколько окон у каждого кластера.
        windows_per_cluster = Counter(int(label) for label in labels)
        print(f"кластеров: {len(alive)}, спикеров: {len(reps)}")
        for name, count in reps.most_common():
            cluster_id = cluster_of_speaker.get(name, -1)
            windows = windows_per_cluster.get(cluster_id, 0)
            nearest = ""
            if cluster_id >= 0 and len(alive) > 1:
                best = max(
                    (cosine(sums[cluster_id], sums[other]), other)
                    for other in alive if other != cluster_id
                )
                nearest = f"  ближайший кластер: cos={best[0]:.3f}"
            print(f"  {name}: реплик {count}, окон {windows}{nearest}")
        return 0

    return 1


if __name__ == "__main__":
    sys.exit(main())

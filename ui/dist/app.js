// asisay-video UI — оболочка над ядром пайплайна.
//
// UI не содержит логики обработки видео: все операции выполняет ядро
// (asisay-video-core), сюда приходят только данные и команды (REQ-00002,
// REQ-00003).

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const el = (id) => document.getElementById(id);

const state = {
  out: "",
  scenes: [],
  activeScene: null,
  running: false,
  // Выделение на кадре активной сцены, пиксели файла кадра.
  roi: null,
  // Чем получен последний распознанный текст и с какой уверенностью.
  regionEngine: null,
  regionConfidence: null,
  regionText: null,
  // Выделение активной сцены в координатах цветного кадра.
  colorRoi: null,
};

// --- Хелперы ---------------------------------------------------------------

function setStatus(text, kind) {
  const status = el("status");
  status.textContent = text;
  status.className = "status" + (kind ? " " + kind : "");
}

function formatTime(seconds) {
  const value = Math.max(0, Math.floor(seconds || 0));
  const m = String(Math.floor(value / 60)).padStart(2, "0");
  const s = String(value % 60).padStart(2, "0");
  return `${m}:${s}`;
}

function snippet(text, limit) {
  const clean = (text || "").replace(/\s+/g, " ").trim();
  return clean.length > limit ? clean.slice(0, limit) + "…" : clean;
}

// --- Этапы пайплайна -------------------------------------------------------

async function initStages() {
  const stages = await invoke("stages");
  el("stages").innerHTML = stages
    .map(
      (stage) =>
        `<li data-slug="${stage.slug}"><span class="stage-name">${stage.title}</span>` +
        `<span class="stage-detail">ожидание</span></li>`
    )
    .join("");
}

function markStage(slug, detail, kind) {
  const item = el("stages").querySelector(`li[data-slug="${slug}"]`);
  if (!item) return;
  item.classList.remove("active", "done");
  if (kind) item.classList.add(kind);
  if (detail) item.querySelector(".stage-detail").textContent = detail;
}

function resetStages() {
  el("stages")
    .querySelectorAll("li")
    .forEach((item) => {
      item.classList.remove("active", "done");
      item.querySelector(".stage-detail").textContent = "ожидание";
    });
}

// --- Запуск обработки ------------------------------------------------------

async function startRun() {
  if (state.running) return;
  const video = el("video-path").value.trim();
  const out = el("out-path").value.trim();
  if (!video) {
    setStatus("укажи путь к видеозаписи", "error");
    return;
  }
  if (!out) {
    setStatus("укажи каталог результата", "error");
    return;
  }

  const tokens = parseInt(el("tokens").value, 10);
  const threads = parseInt(el("threads").value, 10);

  state.running = true;
  state.out = out;
  el("run").disabled = true;
  resetStages();
  resetProgress();
  setStatus("обработка запущена…");

  try {
    await invoke("start_run", {
      request: {
        video,
        out,
        stages: [],
        asrPrompt: el("prompt").value.trim() || null,
        joinTargetTokens: Number.isFinite(tokens) ? tokens : null,
        threads: Number.isFinite(threads) && threads > 0 ? threads : null,
      },
    });
  } catch (error) {
    state.running = false;
    el("run").disabled = false;
    setStatus(String(error), "error");
  }
}

async function onProgress(event) {
  const payload = event.payload;
  // Событие несёт готовое состояние от трекера ядра: slug этапа, процент и
  // счётчик. Этап ищется по slug — по имени варианта он не находится.
  const counter = payload.total > 0 ? `: ${payload.done} из ${payload.total}` : "";
  markStage(
    payload.slug,
    `${payload.detail}${counter}`,
    payload.kind === "Finished" ? "done" : "active"
  );
  setProgress(payload);
  setStatus(`${payload.title} — ${payload.detail}`);
}

function setProgress(payload) {
  const bar = el("progress");
  const fill = el("progress-bar");
  const meta = el("progress-meta");
  if (!bar || !fill) return;

  bar.hidden = false;
  fill.style.width = `${Math.max(0, Math.min(100, payload.percent))}%`;

  const counter = payload.total > 0 ? ` ${payload.done}/${payload.total}` : "";
  meta.textContent = `${Math.round(payload.percent)}% · этап ${payload.stageIndex + 1} из ${payload.stageCount}${counter}`;
}

function resetProgress() {
  const bar = el("progress");
  const fill = el("progress-bar");
  const meta = el("progress-meta");
  if (!bar || !fill) return;
  bar.hidden = true;
  fill.style.width = "0%";
  if (meta) meta.textContent = "";
}

async function onFinished(event) {
  const summary = event.payload;
  state.running = false;
  el("run").disabled = false;
  el("stages")
    .querySelectorAll("li")
    .forEach((item) => {
      item.classList.remove("active");
      item.classList.add("done");
    });
  // Пайплайн дошёл до конца — полоса полная.
  const bar = el("progress");
  const fill = el("progress-bar");
  if (bar && fill) {
    bar.hidden = false;
    fill.style.width = "100%";
  }
  const meta = el("progress-meta");
  if (meta) meta.textContent = "100% · готово";
  setStatus(
    `готово: ${summary.scenes} сцен, ${summary.utterances} реплик, ` +
      `представление ~${summary.representationTokens} токенов`,
    "ok"
  );
  await loadScenes();
  await loadSpeakers();
}

function onFailed(event) {
  state.running = false;
  el("run").disabled = false;
  setStatus(String(event.payload), "error");
}

// --- Сцены -----------------------------------------------------------------

async function loadScenes() {
  const out = el("out-path").value.trim();
  if (!out) {
    setStatus("укажи каталог результата", "error");
    return;
  }
  state.out = out;
  try {
    const scenes = await invoke("load_scenes", { out });
    state.scenes = scenes;
    el("scene-count").textContent = scenes.length ? String(scenes.length) : "";
    renderScenes();
  } catch (error) {
    setStatus(String(error), "error");
  }
}

function renderScenes() {
  const list = el("scene-list");
  if (!state.scenes.length) {
    list.innerHTML = '<p class="empty">Представление не загружено.</p>';
    return;
  }
  list.innerHTML = state.scenes
    .map(
      (scene) =>
        `<div class="scene" data-scene="${scene.sceneId}">` +
        `<div class="scene-head"><span>Сцена ${scene.sceneId}</span>` +
        `<span class="time">${scene.tStart.slice(0, 8)} — ${scene.tEnd.slice(0, 8)}</span></div>` +
        `<div class="ocr">${escapeHtml(snippet(scene.ocrText, 90) || "без текста")}</div>` +
        `<div class="utterance-count">${scene.utterances.length} реплик</div>` +
        `</div>`
    )
    .join("");

  list.querySelectorAll(".scene").forEach((item) => {
    item.addEventListener("click", () => {
      const id = parseInt(item.dataset.scene, 10);
      selectScene(id);
    });
  });
}

async function selectScene(id) {
  const scene = state.scenes.find((item) => item.sceneId === id);
  if (!scene) return;
  state.activeScene = scene;

  el("scene-list")
    .querySelectorAll(".scene")
    .forEach((item) => {
      item.classList.toggle("active", parseInt(item.dataset.scene, 10) === id);
    });

  el("detail-title").textContent = `Сцена ${scene.sceneId}`;
  const frame = await invoke("read_frame", { out: state.out, frame: scene.frame });
  const frames = await invoke("list_frames", { out: state.out });

  el("detail").innerHTML = `
    <div class="frame-wrap" id="frame-wrap">
      <img class="frame" id="frame-img" src="${frame}" alt="Кадр сцены ${scene.sceneId}" />
      <div class="roi-box" id="roi-box" hidden></div>
    </div>
    <div class="block">
      <h3>Текст кадра</h3>
      <div class="ocr-text">${escapeHtml(scene.ocrText || "—")}</div>
    </div>
    <div class="block">
      <h3>Фрагмент кадра</h3>
      <p class="hint">
        Выдели рамку мышью по кадру — распознается текст только этого места.
        Модели уходит кроп выделения, а не кадр целиком.
      </p>
      <div class="row">
        <button class="primary" id="roi-recognize" type="button" disabled>Распознать фрагмент</button>
        <button id="roi-save" type="button" disabled>Сохранить</button>
        <button id="roi-rollback" type="button" disabled>Откатить</button>
      </div>
      <textarea id="roi-text" class="roi-text" rows="3" spellcheck="false"
        placeholder="Распознанный текст фрагмента"></textarea>
      <div id="roi-meta" class="roi-meta"></div>
      <div id="roi-error" class="edit-error"></div>
    </div>
    <div class="block">
      <h3>Реплики</h3>
      <div class="utterances">${
        scene.utterances.length
          ? scene.utterances
              .map(
                (utterance) =>
                  `<div class="utterance"><span class="who">${escapeHtml(
                    utterance.speaker
                  )}</span>${escapeHtml(utterance.text)}</div>`
              )
              .join("")
          : '<p class="empty">В этой сцене никто не говорил.</p>'
      }</div>
    </div>
    <div class="block">
      <h3>Цветной кадр</h3>
      <p class="hint">
        Кадр в натуральном разрешении, без бинаризации — по требованию,
        не на каждом прогоне. Видео заново не декодируется.
      </p>
      <div class="row two">
        <div class="field">
          <label for="color-format">Формат</label>
          <select id="color-format">
            <option value="jpeg" selected>JPEG q90</option>
            <option value="png">PNG</option>
          </select>
        </div>
        <div class="field">
          <label>&nbsp;</label>
          <button class="primary" id="color-get" type="button">Получить цветной кадр</button>
        </div>
      </div>
      <div class="frame-wrap" id="color-frame-wrap" hidden>
        <img class="frame" id="color-frame-img" alt="Цветной кадр сцены" />
        <div class="roi-box" id="color-roi-box" hidden></div>
      </div>
      <div id="color-meta" class="roi-meta"></div>
      <div id="color-error" class="edit-error"></div>
    </div>
    <div class="block">
      <h3>Правка сцены</h3>
      <form class="edit-form" id="edit-form">
        <div class="row two">
          <div class="field">
            <label for="edit-start">Начало</label>
            <input id="edit-start" type="text" value="${scene.tStart}" />
          </div>
          <div class="field">
            <label for="edit-end">Конец</label>
            <input id="edit-end" type="text" value="${scene.tEnd}" />
          </div>
        </div>
        <div class="field">
          <label for="edit-frame">Кадр</label>
          <select id="edit-frame">${frames
            .map(
              (item) =>
                `<option value="${item}" ${
                  item === scene.frame ? "selected" : ""
                }>${item}</option>`
            )
            .join("")}</select>
        </div>
        <p class="hint">
          После сохранения пересобираются индекс и представление — видео заново
          не декодируется.
        </p>
        <div id="edit-error" class="edit-error"></div>
        <div class="row">
          <button class="primary" type="submit">Сохранить правку</button>
        </div>
      </form>
    </div>`;

  el("edit-form").addEventListener("submit", saveEdit);
  initRegion(scene);
  initColorFrame(scene);
}

// --- Цветной кадр сцены (REQ-00017) -----------------------------------------
//
// Цветной кадр берётся по требованию: пользователь выбирает формат (PNG или
// JPEG q90) и жмёт кнопку. Видео заново не декодируется — ядро берёт один
// кадр по времени сцены.

function initColorFrame(scene) {
  const button = el("color-get");
  const wrap = el("color-frame-wrap");
  const image = el("color-frame-img");

  // Выделение живёт в пикселях бинаризованного кадра; ядро отдаёт его уже
  // в координатах цветного кадра.
  state.colorRoi = scene.roiColor || null;

  if (scene.frameColor) {
    showColorFrame(scene.frameColor);
  } else {
    wrap.hidden = true;
  }

  button.addEventListener("click", loadColorFrame);
  image.addEventListener("load", () => drawColorRoi(state.colorRoi));
}

async function loadColorFrame() {
  const scene = state.activeScene;
  if (!scene) return;
  const video = el("video-path").value.trim();
  const error = el("color-error");
  const button = el("color-get");
  error.textContent = "";
  if (!video) {
    error.textContent = "укажи путь к видеозаписи — цветной кадр декодируется из неё";
    return;
  }
  button.disabled = true;
  button.textContent = "Получаем…";
  try {
    const result = await invoke("color_frame", {
      out: state.out,
      video,
      sceneId: scene.sceneId,
      format: el("color-format").value,
    });
    scene.frameColor = result.frame;
    state.colorRoi = result.roi || state.colorRoi;
    await showColorFrame(result.frame, result.dataUrl);
    setStatus(`цветной кадр сцены ${scene.sceneId} получен`, "ok");
  } catch (err) {
    error.textContent = String(err);
  } finally {
    button.disabled = false;
    button.textContent = "Получить цветной кадр";
  }
}

// Показать цветной кадр: свежий — по data-URL, сохранённый ранее — по
// ссылке сцены.
async function showColorFrame(frame, dataUrl) {
  const wrap = el("color-frame-wrap");
  const image = el("color-frame-img");
  try {
    const source = dataUrl || (await invoke("read_frame", { out: state.out, frame }));
    image.src = source;
    wrap.hidden = false;
    el("color-meta").textContent = `кадр: ${frame}`;
    drawColorRoi(state.colorRoi);
  } catch (err) {
    el("color-error").textContent = String(err);
  }
}

// Выделение в координатах цветного кадра: рамка рисуется поверх картинки.
function drawColorRoi(roi) {
  const image = el("color-frame-img");
  const box = el("color-roi-box");
  if (!roi || !image.naturalWidth) {
    box.hidden = true;
    return;
  }
  const rect = image.getBoundingClientRect();
  box.hidden = false;
  box.style.left = `${(roi.x * rect.width) / image.naturalWidth}px`;
  box.style.top = `${(roi.y * rect.height) / image.naturalHeight}px`;
  box.style.width = `${(roi.width * rect.width) / image.naturalWidth}px`;
  box.style.height = `${(roi.height * rect.height) / image.naturalHeight}px`;
}

// --- Фрагмент кадра (REQ-00015) --------------------------------------------
//
// Выделение задаётся мышью по кадру и переводится в пиксели файла кадра:
// именно в этой системе лежат блоки машинного OCR, поэтому ручной текст
// сопоставляется с машинным без пересчёта.

function initRegion(scene) {
  const img = el("frame-img");
  const wrap = el("frame-wrap");
  const box = el("roi-box");
  const button = el("roi-recognize");
  let drag = null;

  state.regionEngine = null;
  state.regionConfidence = null;
  state.regionText = null;

  // Сохранённое выделение показывается сразу: видно, что в сцене уже есть.
  const saved = scene.ocrRegions && scene.ocrRegions.length
    ? scene.ocrRegions[scene.ocrRegions.length - 1]
    : null;
  if (scene.roi) {
    state.roi = scene.roi;
    drawRoi(scene.roi);
  } else {
    state.roi = null;
    box.hidden = true;
  }
  if (saved) {
    state.regionEngine = saved.engine;
    state.regionConfidence = saved.confidence;
    state.regionText = saved.text;
    el("roi-text").value = saved.text;
    el("roi-meta").textContent = regionMeta(saved.engine, saved.confidence, saved.created);
    el("roi-save").disabled = false;
    el("roi-rollback").disabled = false;
  } else {
    el("roi-text").value = "";
    el("roi-meta").textContent = "";
    el("roi-save").disabled = true;
    el("roi-rollback").disabled = true;
  }

  const refresh = () => {
    button.disabled = !state.roi;
    // Кадр мог ещё не загрузиться: без его размеров рамку не нарисовать.
    if (state.roi) drawRoi(state.roi);
  };
  if (img.complete && img.naturalWidth) refresh();
  else img.addEventListener("load", refresh);

  wrap.addEventListener("pointerdown", (event) => {
    if (!img.naturalWidth) return;
    event.preventDefault();
    drag = pointInFrame(event, img);
    wrap.setPointerCapture(event.pointerId);
  });

  wrap.addEventListener("pointermove", (event) => {
    if (!drag) return;
    state.roi = normalizeRoi(drag, pointInFrame(event, img));
    drawRoi(state.roi);
    refresh();
  });

  const finish = (event) => {
    if (!drag) return;
    drag = null;
    try {
      wrap.releasePointerCapture(event.pointerId);
    } catch (error) {
      /* указатель уже отпущен */
    }
    // Слишком мелкое выделение — это случайный клик, а не фрагмент.
    if (!state.roi || state.roi.width < 4 || state.roi.height < 4) {
      state.roi = null;
      box.hidden = true;
      refresh();
    }
  };
  wrap.addEventListener("pointerup", finish);
  wrap.addEventListener("pointercancel", finish);

  button.addEventListener("click", recognizeRegion);
  el("roi-save").addEventListener("click", saveRegion);
  el("roi-rollback").addEventListener("click", rollbackRegion);
}

// Точка события в пикселях файла кадра.
function pointInFrame(event, img) {
  const rect = img.getBoundingClientRect();
  return {
    x: (event.clientX - rect.left) * (img.naturalWidth / rect.width),
    y: (event.clientY - rect.top) * (img.naturalHeight / rect.height),
  };
}

// Прямоугольник выделения из двух точек.
function normalizeRoi(from, to) {
  return {
    x: Math.max(0, Math.min(from.x, to.x)),
    y: Math.max(0, Math.min(from.y, to.y)),
    width: Math.abs(to.x - from.x),
    height: Math.abs(to.y - from.y),
  };
}

// Показать выделение поверх кадра: пиксели кадра → экранные координаты.
function drawRoi(roi) {
  const img = el("frame-img");
  const box = el("roi-box");
  if (!roi || !img.naturalWidth) {
    box.hidden = true;
    return;
  }
  const rect = img.getBoundingClientRect();
  box.hidden = false;
  box.style.left = `${(roi.x * rect.width) / img.naturalWidth}px`;
  box.style.top = `${(roi.y * rect.height) / img.naturalHeight}px`;
  box.style.width = `${(roi.width * rect.width) / img.naturalWidth}px`;
  box.style.height = `${(roi.height * rect.height) / img.naturalHeight}px`;
}

// Подпись под распознанным фрагментом.
function regionMeta(engine, confidence, created) {
  const value = confidence === null || confidence === undefined ? "нет (модель)" : confidence.toFixed(2);
  return `движок: ${engine} · уверенность: ${value}${created ? ` · ${created}` : ""}`;
}

async function recognizeRegion() {
  const scene = state.activeScene;
  if (!scene || !state.roi) return;
  const error = el("roi-error");
  const button = el("roi-recognize");
  error.textContent = "";
  button.disabled = true;
  button.textContent = "Распознаём…";
  try {
    const result = await invoke("recognize_region", {
      out: state.out,
      sceneId: scene.sceneId,
      roi: state.roi,
    });
    state.regionEngine = result.engine;
    state.regionConfidence = result.confidence;
    state.regionText = result.text;
    el("roi-text").value = result.text;
    el("roi-meta").textContent = regionMeta(result.engine, result.confidence, result.created);
    el("roi-save").disabled = false;
    el("roi-rollback").disabled = false;
    setStatus(`фрагмент сцены ${scene.sceneId} распознан`, "ok");
  } catch (err) {
    error.textContent = String(err);
  } finally {
    button.disabled = !state.roi;
    button.textContent = "Распознать фрагмент";
  }
}

async function saveRegion() {
  const scene = state.activeScene;
  if (!scene || !state.roi) return;
  const error = el("roi-error");
  error.textContent = "";
  const text = el("roi-text").value;
  // Правленый вручную текст — движок «manual»: так в записи видно, что
  // строку поправил человек, а не машина.
  const edited = state.regionText !== null && state.regionText !== text;
  const engine = edited ? "manual" : state.regionEngine || "manual";
  const confidence = edited ? null : state.regionConfidence;
  try {
    const result = await invoke("apply_region", {
      out: state.out,
      sceneId: scene.sceneId,
      roi: state.roi,
      text,
      engine,
      confidence,
    });
    setStatus(
      `фрагмент сцены ${result.scene.sceneId} сохранён; пересобрано ${result.scenes} сцен, ` +
        `${result.utterances} реплик`,
      "ok"
    );
    await loadScenes();
    await selectScene(result.scene.sceneId);
  } catch (err) {
    error.textContent = String(err);
  }
}

async function rollbackRegion() {
  const scene = state.activeScene;
  if (!scene) return;
  const error = el("roi-error");
  error.textContent = "";
  try {
    const result = await invoke("rollback_region", {
      out: state.out,
      sceneId: scene.sceneId,
    });
    setStatus(
      `ручной результат сцены ${result.scene.sceneId} убран; пересобрано ${result.scenes} сцен`,
      "ok"
    );
    await loadScenes();
    await selectScene(result.scene.sceneId);
  } catch (err) {
    error.textContent = String(err);
  }
}

async function saveEdit(event) {
  event.preventDefault();
  const scene = state.activeScene;
  if (!scene) return;
  const error = el("edit-error");
  error.textContent = "";
  try {
    const result = await invoke("update_scene", {
      out: state.out,
      sceneId: scene.sceneId,
      tStart: el("edit-start").value.trim(),
      tEnd: el("edit-end").value.trim(),
      frame: el("edit-frame").value,
    });
    setStatus(
      `сцена ${result.scene.sceneId} сохранена; пересобрано ${result.scenes} сцен, ` +
        `${result.utterances} реплик`,
      "ok"
    );
    await loadScenes();
    await selectScene(result.scene.sceneId);
  } catch (err) {
    error.textContent = String(err);
  }
}

// --- Поиск -----------------------------------------------------------------

async function loadSpeakers() {
  try {
    const speakers = await invoke("speakers", { out: state.out });
    const select = el("speaker");
    const current = select.value;
    select.innerHTML =
      '<option value="">Все спикеры</option>' +
      speakers.map((item) => `<option value="${item}">${item}</option>`).join("");
    select.value = current;
  } catch (error) {
    /* фильтр не критичен */
  }
}

async function runSearch() {
  const query = el("query").value.trim();
  if (!query) {
    el("results").innerHTML = "";
    return;
  }
  try {
    const hits = await invoke("search", {
      out: state.out,
      query,
      speaker: el("speaker").value || null,
    });
    if (!hits.length) {
      el("results").innerHTML = '<p class="empty">Ничего не найдено.</p>';
      return;
    }
    el("results").innerHTML = hits
      .map(
        (hit) =>
          `<div class="result" data-scene="${hit.sceneId}">` +
          `<div class="meta"><span>Сцена ${hit.sceneId}</span>` +
          `<span>${hit.tStart.slice(0, 8)}</span>` +
          `<span>${hit.kind === "speech" ? hit.speaker : "экран"}</span></div>` +
          `<div>${escapeHtml(snippet(hit.snippet, 160))}</div>` +
          `</div>`
      )
      .join("");
    el("results")
      .querySelectorAll(".result")
      .forEach((item) => {
        item.addEventListener("click", () => {
          const id = parseInt(item.dataset.scene, 10);
          selectScene(id);
          const scene = el("scene-list").querySelector(`.scene[data-scene="${id}"]`);
          if (scene) scene.scrollIntoView({ block: "nearest" });
        });
      });
  } catch (error) {
    el("results").innerHTML = `<p class="empty">${escapeHtml(String(error))}</p>`;
  }
}

// --- Обзор файлов ----------------------------------------------------------
//
// Диалоги открываются ядром приложения (Rust-команды): JS-обвязки плагина
// в проекте нет, фронтенд статический — Node в рантайме не нужен
// (REQ-00003).

async function pickVideo() {
  const selected = await invoke("pick_video");
  if (selected) el("video-path").value = selected;
}

async function pickOut() {
  const selected = await invoke("pick_out_dir");
  if (selected) el("out-path").value = selected;
}

// --- Служебное -------------------------------------------------------------

function escapeHtml(text) {
  return String(text)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

async function init() {
  await initStages();
  el("version").textContent = "pipeline " + (await invoke("pipeline_version"));
  listen("pipeline://progress", onProgress);
  listen("pipeline://finished", onFinished);
  listen("pipeline://failed", onFailed);

  el("run").addEventListener("click", startRun);
  el("reload").addEventListener("click", loadScenes);
  el("do-search").addEventListener("click", runSearch);
  el("query").addEventListener("keydown", (event) => {
    if (event.key === "Enter") runSearch();
  });
  el("pick-video").addEventListener("click", pickVideo);
  el("pick-out").addEventListener("click", pickOut);
}

init();

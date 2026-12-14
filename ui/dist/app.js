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
  // Слои текущего или последнего прогона (имена для машины): по ним
  // отмечаются этапы (REQ-00022).
  runStages: [],
  // Текущий прогон — «Анализ сцен»: только детект (REQ-00022).
  analysis: false,
  // Слой сцен каталога результата — по нему решает, что выполнит
  // «Обработать» (REQ-00022); null — ещё не спрашивали.
  layer: null,
  // Каталог результата, из которого показаны сцены; пусто — сцены не из
  // каталога результата.
  scenesOut: "",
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

// Таймкод `ЧЧ:ММ:СС.мс` в секунды. Время в записи сцены — строка, поэтому
// разбор нужен и плееру, и таймлайну (REQ-00018, REQ-00019).
function parseTimecode(value) {
  const parts = String(value || "").trim().split(":");
  if (parts.length !== 3) return 0;
  const hours = Number(parts[0]);
  const minutes = Number(parts[1]);
  const seconds = Number(parts[2]);
  if (!Number.isFinite(hours) || !Number.isFinite(minutes) || !Number.isFinite(seconds)) {
    return 0;
  }
  return hours * 3600 + minutes * 60 + seconds;
}

// Миллисекунды в человекочитаемое время `ЧЧ:ММ:СС`.
function formatDuration(ms) {
  const total = Math.max(0, Math.floor((ms || 0) / 1000));
  const h = String(Math.floor(total / 3600)).padStart(2, "0");
  const m = String(Math.floor((total % 3600) / 60)).padStart(2, "0");
  const s = String(total % 60).padStart(2, "0");
  return `${h}:${m}:${s}`;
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

// Слои после детекта: их выполняет «Обработать», когда сцены этой записи уже
// лежат в каталоге результата (REQ-00022).
const STAGES_AFTER_DETECT = ["frame", "asr", "join", "index", "desc"];

// Запустить прогон. `stages` — слои прогона; «Анализ сцен» передаёт один
// детект, «Обработать» без аргумента сама решает, полный это прогон или
// продолжение после анализа.
async function startRun(stages, analysis) {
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

  // Сцены этой записи уже есть — детект не повторяется, ручные правки сцен
  // не затираются (REQ-00022).
  if (!stages) {
    await refreshRunPlan();
    stages = state.layer && state.layer.sameRecording ? STAGES_AFTER_DETECT : [];
  }

  state.running = true;
  state.analysis = Boolean(analysis);
  state.out = out;
  state.runStages =
    stages.length > 0
      ? stages
      : Array.from(el("stages").querySelectorAll("li"), (item) => item.dataset.slug);
  setRunButtons(true);
  resetStages();
  resetProgress();
  setStatus(state.analysis ? "анализ сцен запущен…" : "обработка запущена…");

  try {
    await invoke("start_run", {
      request: {
        video,
        out,
        stages,
        asrPrompt: el("prompt").value.trim() || null,
        joinTargetTokens: Number.isFinite(tokens) ? tokens : null,
        threads: Number.isFinite(threads) && threads > 0 ? threads : null,
      },
    });
  } catch (error) {
    state.running = false;
    setRunButtons(false);
    setStatus(String(error), "error");
  }
}

// Кнопки запуска на время прогона недоступны обе: прогон один.
function setRunButtons(disabled) {
  el("run").disabled = disabled;
  el("analyze").disabled = disabled;
}

// «Анализ сцен»: только детект — сцены выделяются на таймлайне, остальное
// ждёт «Обработать» (REQ-00022).
function analyzeScenes() {
  return startRun(["scene"], true);
}

function runProcessing() {
  return startRun(null, false);
}

let planTicket = 0;

// Что выполнит «Обработать» (REQ-00022): продолжение после «Анализа сцен» —
// сцены этой записи уже в каталоге результата, — или полный прогон.
async function refreshRunPlan() {
  const video = el("video-path").value.trim();
  const out = el("out-path").value.trim();
  const ticket = ++planTicket;
  state.layer = null;
  if (!video || !out) {
    el("run-plan").textContent = "";
    return;
  }
  try {
    const layer = await invoke("scene_layer", { out, video });
    if (ticket !== planTicket) return;
    state.layer = layer;
    el("run-plan").textContent = layer.sameRecording
      ? `Обработать продолжит с этапа кадров: сцены этой записи уже есть (${layer.scenes}). ` +
        "Пересчитать сцены — «Анализ сцен»."
      : "Обработать выполнит полный прогон, с детектом сцен.";
  } catch (error) {
    if (ticket !== planTicket) return;
    el("run-plan").textContent = "";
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

  // Ядро присылает номер и число слоёв в змеином регистре (`stage_index`):
  // читаются оба написания, иначе строка хода показывала «этап NaN».
  const stageIndex = payload.stageIndex ?? payload.stage_index;
  const stageCount = payload.stageCount ?? payload.stage_count;
  const counter = payload.total > 0 ? ` ${payload.done}/${payload.total}` : "";
  const stage =
    Number.isInteger(stageIndex) && stageCount > 0
      ? ` · этап ${stageIndex + 1} из ${stageCount}`
      : "";
  meta.textContent = `${Math.round(payload.percent)}%${stage}${counter}`;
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
  setRunButtons(false);
  // Отмечаются только слои, что входили в прогон: «Анализ сцен» выполняет
  // один детект, остальные этапы ждут «Обработать» (REQ-00022).
  el("stages")
    .querySelectorAll("li")
    .forEach((item) => {
      item.classList.remove("active");
      item.classList.toggle("done", state.runStages.includes(item.dataset.slug));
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
  if (state.analysis) {
    setStatus(
      `анализ сцен готов: ${summary.scenes} сцен — выделены на таймлайне; ` +
        "поправьте границы и нажмите «Обработать»",
      "ok"
    );
  } else {
    setStatus(
      `готово: ${summary.scenes} сцен, ${summary.utterances} реплик, ` +
        `представление ~${summary.representationTokens} токенов`,
      "ok"
    );
  }
  await loadScenes();
  // После обработки у открытой сцены появился кадр — панель перерисовывается,
  // иначе до повторного выбора висело бы «кадр ещё не создан».
  if (!state.analysis && state.activeScene) {
    const open = state.scenes.find((scene) => scene.sceneId === state.activeScene.sceneId);
    if (open) await selectScene(open.sceneId);
  }
  await loadSpeakers();
}

function onFailed(event) {
  state.running = false;
  setRunButtons(false);
  setStatus(String(event.payload), "error");
}

// --- Воспроизведение записи (REQ-00019) -------------------------------------
//
// Запись отдаёт локальный потоковый сервер приложения (127.0.0.1): файл
// как есть, без перекодирования, с range-запросами — перемотка читает только
// нужный кусок записи. Звук включён по умолчанию.

const player = {
  video: null,
  // Последний ответ ядра о записи: путь, длительность, доступность.
  media: null,
  muted: false,
};

function initPlayer() {
  const video = el("player");
  player.video = video;
  // Звук включён по умолчанию (решение владельца 11.12).
  video.volume = 1;
  video.muted = false;

  video.addEventListener("timeupdate", onPlayerTime);
  video.addEventListener("loadedmetadata", onPlayerTime);
  video.addEventListener("error", onPlayerError);

  el("media-pick").addEventListener("click", pickAndSetMedia);
  el("media-reload").addEventListener("click", () => loadMedia(true));
  el("player-go").addEventListener("click", goToMoment);
  el("player-prev").addEventListener("click", () => stepScene(-1));
  el("player-next").addEventListener("click", () => stepScene(1));
  el("player-volume").addEventListener("input", (event) => {
    video.volume = Number(event.target.value);
    video.muted = false;
    player.muted = false;
    el("player-mute").textContent = "Звук: вкл";
  });
  el("player-mute").addEventListener("click", toggleMute);
}

// Запись из метаданных результата: ссылка лежит в `meta.json` и переживает
// перезапуск интерфейса.
// `force` — перезагрузить источник и у той же записи (кнопка
// «Переподключить»); перечитка сцен плеер не перезагружает.
async function loadMedia(force) {
  const out = el("out-path").value.trim();
  if (!out) return;
  try {
    const view = await invoke("media_source", { out });
    applyMedia(view, Boolean(force));
  } catch (error) {
    showMediaError(String(error));
  }
}

// `force` — перезагрузить источник и у той же записи («Переподключить»).
function applyMedia(view, force) {
  const video = el("player");
  const error = el("media-error");
  // Та же запись уже в плеере: источник не перезагружается. Адрес записи
  // меняется при каждом подключении, а перезагрузка сбрасывала бы позицию
  // воспроизведения после каждой перечитки сцен.
  const sameRecording =
    !force &&
    view.available &&
    player.media &&
    player.media.available &&
    player.media.path === view.path &&
    video.getAttribute("src");
  player.media = view;

  if (!view.available) {
    video.removeAttribute("src");
    video.load();
    video.hidden = true;
    el("media-meta").textContent = "";
    showMediaError(view.error || "запись недоступна");
    renderTimeline();
    return;
  }

  error.hidden = true;
  video.hidden = false;
  if (!sameRecording && video.getAttribute("src") !== view.url) {
    video.setAttribute("src", view.url);
    video.load();
  }
  el("media-meta").textContent = `${view.path} · ${formatDuration(view.durationMs)}`;
  // Шкала строится по длительности записи — до какого-либо прогона
  // (REQ-00022).
  renderTimeline();
}

function showMediaError(message) {
  const error = el("media-error");
  error.hidden = false;
  error.textContent = message;
}

// Запись указана вручную: файл перемещён или удалён.
async function pickAndSetMedia() {
  const out = el("out-path").value.trim();
  if (!out) {
    setStatus("укажи каталог результата", "error");
    return;
  }
  const selected = await invoke("pick_video");
  if (!selected) return;
  try {
    const view = await invoke("set_media", { out, path: selected });
    applyMedia(view);
    if (view.available) {
      setStatus(`запись подключена: ${view.path}`, "ok");
    } else {
      showMediaError(view.error || "запись недоступна");
    }
  } catch (error) {
    showMediaError(String(error));
  }
}

// Запись выбрана в форме обработки: подключить её к плееру сразу, без
// прогона (REQ-00022). Одного поля мало — подключение ждёт и запись, и
// каталог результата: ссылка на запись хранится в его `meta.json`.
// Вызывается вместе с `refreshRunPlan` (`sourceFieldsChanged`).
let attachTicket = 0;

async function attachPickedVideo() {
  const out = el("out-path").value.trim();
  const path = el("video-path").value.trim();
  if (!out || !path) return;
  // Ответы приходят в порядке выполнения, а не вызова: устаревший ответ не
  // должен подключать плеер к прежней записи.
  const ticket = ++attachTicket;
  try {
    const view = await invoke("set_media", { out, path });
    if (ticket !== attachTicket) return;
    // Неудачное подключение не трогает плеер: опечатка в пути не должна
    // отключать запись, которая уже подключена.
    if (!view.available) {
      showMediaError(view.error || "запись недоступна");
      return;
    }
    state.out = out;
    applyMedia(view);
    setStatus("запись подключена — можно смотреть; сцены найдёт «Анализ сцен»", "ok");
  } catch (error) {
    if (ticket !== attachTicket) return;
    showMediaError(String(error));
  }
}

// Кодек не поддерживается или файл не читается: понятное сообщение без
// падения — перекодирование не выполняется.
function onPlayerError() {
  showMediaError(
    "запись не проигрывается: кодек не поддерживается или файл недоступен — " +
      "перекодирование не выполняется"
  );
}

function onPlayerTime() {
  const video = player.video;
  if (!video) return;
  const duration = Number.isFinite(video.duration) ? video.duration : 0;
  el("player-time").textContent = `${formatDuration(video.currentTime * 1000)} / ${formatDuration(duration * 1000)}`;
  highlightSceneAt(video.currentTime);
}

// Играть с произвольного момента: таймкод или секунды.
function goToMoment() {
  const raw = el("player-moment").value.trim();
  if (!raw) return;
  const seconds = raw.includes(":") ? parseTimecode(raw) : Number(raw);
  if (!Number.isFinite(seconds) || seconds < 0) {
    setStatus("некорректный момент", "error");
    return;
  }
  playFrom(seconds);
}

// Смотреть с позиции: начало сцены, реплики или произвольный момент.
function playFrom(seconds) {
  const video = player.video;
  if (!video || !video.getAttribute("src")) {
    setStatus("запись не подключена", "error");
    return;
  }
  video.currentTime = Math.max(0, seconds);
  const attempt = video.play();
  if (attempt && typeof attempt.catch === "function") {
    attempt.catch(() => {
      // Браузер может запретить автозапуск — сообщение понятнее падения.
      showMediaError("воспроизведение не началось: нажмите play в плеере");
    });
  }
}

// Переход к соседней сцене: по кнопке, как в плеере.
function stepScene(direction) {
  // До анализа сцен кнопки перешагивают границы предварительных отрезков
  // (REQ-00022).
  if (!state.scenes.length && timeline.prelimStep > 0) {
    const video = player.video;
    if (!video || !video.getAttribute("src")) return;
    const step = timeline.prelimStep;
    const edge =
      direction > 0
        ? (Math.floor(video.currentTime / step) + 1) * step
        : Math.ceil(video.currentTime / step - 1) * step;
    if (edge >= 0 && edge < timeline.duration) playFrom(edge);
    return;
  }
  const scene = currentScene();
  if (!scene) return;
  const scenes = state.scenes;
  const index = scenes.findIndex((item) => item.sceneId === scene.sceneId);
  const next = scenes[index + direction];
  if (!next) return;
  playFrom(parseTimecode(next.tStart));
  selectScene(next.sceneId);
}

function toggleMute() {
  const video = player.video;
  if (!video) return;
  player.muted = !video.muted;
  video.muted = player.muted;
  el("player-mute").textContent = player.muted ? "Звук: выкл" : "Звук: вкл";
}

// Сцена под моментом воспроизведения.
function sceneAt(seconds) {
  return (
    state.scenes.find((scene) => {
      const start = parseTimecode(scene.tStart);
      const end = parseTimecode(scene.tEnd);
      return seconds >= start && seconds < end;
    }) || null
  );
}

// Текущая сцена: выбранная пользователем или та, что сейчас играет.
function currentScene() {
  if (player.video && player.video.getAttribute("src")) {
    const playing = sceneAt(player.video.currentTime);
    if (playing) return playing;
  }
  return state.activeScene;
}

// Подсветка текущей сцены при воспроизведении (REQ-00018, REQ-00019).
function highlightSceneAt(seconds) {
  const scene = sceneAt(seconds);
  const id = scene ? scene.sceneId : null;
  el("scene-list")
    .querySelectorAll(".scene")
    .forEach((item) => {
      item.classList.toggle("playing", parseInt(item.dataset.scene, 10) === id);
    });
  if (state.onCurrentScene) state.onCurrentScene(id);
}



// --- Таймлайн сцен (REQ-00018) ----------------------------------------------
//
// Таймлайн — представление, а не новый слой данных: он строится из
// готовых `scenes.jsonl` и `transcript.json`, повторный прогон пайплайна не
// нужен. Шкала линейная: время → положение, ширина блока пропорциональна
// длительности сцены. Кадры сцен заранее не грузятся — иначе интерфейс
// открыл бы 121 кадр.

const timeline = {
  // Множитель масштаба к масштабу «вся запись».
  zoom: 1,
  // Пикселей в секунду при текущем масштабе.
  pxPerSecond: 0,
  // Длительность шкалы, с.
  duration: 0,
  // Момент под курсором, с.
  cursor: null,
  // Шаг предварительной разбивки, с; 0 — на шкале блоки сцен (REQ-00022).
  prelimStep: 0,
};

// Шаг меток времени: подбирается так, чтобы подписи не наезжали друг на
// друга (не ближе 70 px).
const TIMELINE_STEPS = [1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600];

function initTimeline() {
  el("timeline-zoom").addEventListener("input", (event) => {
    timeline.zoom = Number(event.target.value);
    renderTimeline();
  });
  el("timeline-fit").addEventListener("click", () => {
    timeline.zoom = 1;
    el("timeline-zoom").value = "1";
    renderTimeline();
  });
  el("timeline-play").addEventListener("click", () => {
    if (timeline.cursor === null) {
      setStatus("укажите момент на шкале", "error");
      return;
    }
    playFrom(timeline.cursor);
  });

  // Текущая сцена подсвечивается на шкале при воспроизведении.
  state.onCurrentScene = (id) => {
    el("timeline-blocks")
      .querySelectorAll(".timeline-block")
      .forEach((block) => {
        block.classList.toggle(
          "current",
          id !== null && parseInt(block.dataset.scene, 10) === id
        );
      });
    // До анализа сцен подсвечивается текущий предварительный отрезок
    // (REQ-00022).
    const seconds = player.video ? player.video.currentTime : 0;
    const current =
      timeline.prelimStep > 0 ? Math.floor(seconds / timeline.prelimStep) : -1;
    el("timeline-blocks")
      .querySelectorAll(".timeline-seg")
      .forEach((segment) => {
        segment.classList.toggle("current", parseInt(segment.dataset.seg, 10) === current);
      });
  };
}

// Сцены по времени: порядок шкалы задаётся временем, а не идентификатором.
function sortedScenes() {
  return state.scenes
    .slice()
    .sort((a, b) => parseTimecode(a.tStart) - parseTimecode(b.tStart));
}

// Длительность шкалы: конец последней сцены, но не меньше длительности
// записи из метаданных.
function timelineDuration() {
  let end = 0;
  for (const scene of sortedScenes()) {
    end = Math.max(end, parseTimecode(scene.tEnd));
  }
  if (player.media && player.media.durationMs) {
    end = Math.max(end, player.media.durationMs / 1000);
  }
  return end;
}

function tickStep(pxPerSecond) {
  for (const step of TIMELINE_STEPS) {
    if (step * pxPerSecond >= 70) return step;
  }
  return TIMELINE_STEPS[TIMELINE_STEPS.length - 1];
}

// Шаг предварительной разбивки (REQ-00022): «круглое» число секунд из ряда,
// при котором отрезков получается не больше PRELIM_MAX_SEGMENTS.
const PRELIM_STEPS = [5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600];
const PRELIM_MAX_SEGMENTS = 100;

function prelimStep(duration) {
  for (const step of PRELIM_STEPS) {
    if (duration <= step * PRELIM_MAX_SEGMENTS) return step;
  }
  // Запись длиннее ста часов: шаг растёт кратно часу.
  return Math.ceil(duration / PRELIM_MAX_SEGMENTS / 3600) * 3600;
}

// Шаг — коротко: «30 с», «1 мин», «2 ч».
function formatStep(step) {
  if (step % 3600 === 0) return `${step / 3600} ч`;
  if (step % 60 === 0) return `${step / 60} мин`;
  return `${step} с`;
}

// Форма слова по числу: 1 отрезок, 2 отрезка, 5 отрезков.
function plural(count, forms) {
  const mod10 = count % 10;
  const mod100 = count % 100;
  if (mod10 === 1 && mod100 !== 11) return forms[0];
  if (mod10 >= 2 && mod10 <= 4 && (mod100 < 12 || mod100 > 14)) return forms[1];
  return forms[2];
}

const SEGMENT_WORDS = ["отрезок", "отрезка", "отрезков"];

// Границы предварительных отрезков, с: `[начало, конец]`. Все равные,
// последний — короче; остаток короче секунды отдельного отрезка не образует
// — достаётся последнему.
function prelimBounds(duration) {
  const step = timeline.prelimStep;
  const bounds = [];
  for (let start = 0; start < duration; start += step) {
    const end = duration - start < step + 1 ? duration : start + step;
    bounds.push([start, end]);
    // Последний отрезок дошёл до конца записи — остатка больше нет.
    if (end === duration) break;
  }
  return bounds;
}

// Предварительная разбивка: равные отрезки на всю запись. Только
// навигация — артефакт не заводится, сцен она не создаёт (REQ-00022).
function prelimSegmentsHtml(duration, pxPerSecond) {
  let html = "";
  for (const [index, [start, end]] of prelimBounds(duration).entries()) {
    const from = formatDuration(start * 1000);
    const to = formatDuration(end * 1000);
    const width = (end - start) * pxPerSecond;
    const label = width > 70 ? `<span class="timeline-label">${from}</span>` : "";
    html +=
      `<div class="timeline-seg" data-seg="${index}" ` +
      `style="left:${start * pxPerSecond}px;width:${width}px" ` +
      `title="Предварительный отрезок ${from} — ${to}">` +
      label +
      `</div>`;
  }
  return html;
}

function renderTimeline() {
  const scenes = sortedScenes();
  const strip = el("timeline");
  const blocks = el("timeline-blocks");
  const ticks = el("timeline-ticks");
  const scroll = el("timeline-scroll");

  // Шкала строится и без сцен — по длительности записи (REQ-00022); нет ни
  // записи, ни сцен — показывать нечего.
  const duration = timelineDuration();
  if (duration <= 0) {
    timeline.prelimStep = 0;
    blocks.innerHTML = "";
    ticks.innerHTML = "";
    strip.style.width = "100%";
    el("timeline-meta").textContent = "";
    return;
  }

  const available = Math.max(320, scroll.clientWidth - 16);
  const fit = duration > 0 ? available / duration : 1;
  const pxPerSecond = fit * timeline.zoom;
  timeline.pxPerSecond = pxPerSecond;
  timeline.duration = duration;

  const width = Math.max(available, duration * pxPerSecond);
  strip.style.width = `${width}px`;

  // До анализа сцен — предварительная разбивка равными отрезками
  // (REQ-00022).
  timeline.prelimStep = scenes.length ? 0 : prelimStep(duration);
  blocks.innerHTML = scenes.length
    ? scenes
      .map((scene) => {
        const start = parseTimecode(scene.tStart);
        const end = parseTimecode(scene.tEnd);
        const left = start * pxPerSecond;
        // Ширина пропорциональна длительности; минимальный пиксель — чтобы
        // короткая сцена не схлопнулась (допуск приёмки — 1 px).
        const blockWidth = Math.max(1, (end - start) * pxPerSecond);
        const label =
          blockWidth > 70 ? `<span class="timeline-label">${scene.tStart.slice(0, 8)}</span>` : "";
        const utterances = (scene.utterances || [])
          .map((utterance) => {
            const uStart = parseTimecode(utterance.tStart);
            const uEnd = parseTimecode(utterance.tEnd);
            const offset = (uStart - start) * pxPerSecond;
            const uWidth = Math.max(1, (uEnd - uStart) * pxPerSecond);
            return `<span class="timeline-utterance" style="left:${offset}px;width:${uWidth}px"></span>`;
          })
          .join("");
        return (
          `<div class="timeline-block${scene.disabled ? " cut" : ""}" data-scene="${scene.sceneId}" ` +
          `style="left:${left}px;width:${blockWidth}px" ` +
          `title="Сцена ${scene.sceneId} · ${scene.tStart} — ${scene.tEnd}${scene.disabled ? " · не распознавать" : ""}">` +
          label +
          utterances +
          `</div>`
        );
      })
      .join("")
    : prelimSegmentsHtml(duration, pxPerSecond);

  const step = tickStep(pxPerSecond);
  let tickHtml = "";
  for (let t = 0; t <= duration; t += step) {
    tickHtml +=
      `<div class="timeline-tick" style="left:${t * pxPerSecond}px">` +
      `<span>${formatDuration(t * 1000)}</span></div>`;
  }
  ticks.innerHTML = tickHtml;

  const scale = `${formatDuration(duration * 1000)} · ×${timeline.zoom}`;
  const segments = timeline.prelimStep > 0 ? prelimBounds(duration).length : 0;
  el("timeline-meta").textContent = scenes.length
    ? `${scenes.length} сцен · ${scale}`
    : `предварительно: ${segments} ${plural(segments, SEGMENT_WORDS)} по ` +
      `${formatStep(timeline.prelimStep)} · ${scale} — сцен нет, выполните «Анализ сцен»`;
  el("timeline-scale").textContent = `${Math.round(pxPerSecond)} px/с`;

  // Блоки и реплики — по событию делегата: список перерисовывается целиком.
  blocks.onclick = (event) => {
    const block = event.target.closest(".timeline-block");
    if (!block) return;
    const id = parseInt(block.dataset.scene, 10);
    selectScene(id);
  };

  const placeCursor = (event) => {
    const rect = strip.getBoundingClientRect();
    const x = event.clientX - rect.left;
    timeline.cursor = Math.max(0, Math.min(duration, x / pxPerSecond));
    el("timeline-cursor").style.left = `${x}px`;
    el("timeline-cursor-label").textContent = formatDuration(timeline.cursor * 1000);
  };
  strip.onclick = placeCursor;
  strip.ondblclick = (event) => {
    placeCursor(event);
    playFrom(timeline.cursor);
  };
}

// --- Операции со сценой: разбивка, слияние, выключка ------------------------
//
// Разбивка делит сцену по выбранному моменту, слияние — только с соседней
// сценой без зазора, выключка помечает сцену «не распознавать» (REQ-00020,
// REQ-00021).

// Момент разбивки в миллисекундах: из поля момента или из позиции плеера.
function splitMomentMs(scene) {
  const raw = el("player-moment").value.trim();
  if (raw) {
    const seconds = raw.includes(":") ? parseTimecode(raw) : Number(raw);
    if (!Number.isFinite(seconds)) return null;
    return Math.round(seconds * 1000);
  }
  const video = player.video;
  if (video && video.getAttribute("src")) {
    return Math.round((video.currentTime || 0) * 1000);
  }
  // Без плеера — середина сцены.
  return Math.round((scene.tStartMs + scene.tEndMs) / 2);
}

async function splitActiveScene() {
  const scene = state.activeScene;
  if (!scene) return;
  const error = el("scene-op-error");
  error.textContent = "";
  const atMs = splitMomentMs(scene);
  if (atMs === null || atMs <= scene.tStartMs || atMs >= scene.tEndMs) {
    error.textContent = "момент разбивки должен быть внутри сцены";
    return;
  }
  try {
    const result = await invoke("split_scene", {
      out: state.out,
      sceneId: scene.sceneId,
      atMs,
      video: el("video-path").value.trim() || null,
    });
    setStatus(
      `сцена ${result.first.sceneId} разбита: ${result.first.tStart} — ${result.first.tEnd} и ` +
        `${result.second.tStart} — ${result.second.tEnd}; пересобрано ${result.scenes} сцен, ` +
        `${result.utterances} реплик`,
      "ok"
    );
    await loadScenes();
    await selectScene(result.second.sceneId);
  } catch (err) {
    error.textContent = String(err);
  }
}

async function mergeWithNext() {
  const scene = state.activeScene;
  if (!scene) return;
  const error = el("scene-op-error");
  error.textContent = "";
  const scenes = sortedScenes();
  const index = scenes.findIndex((item) => item.sceneId === scene.sceneId);
  const next = scenes[index + 1];
  if (!next) {
    error.textContent = "следующей сцены нет";
    return;
  }
  try {
    const result = await invoke("merge_scenes", {
      out: state.out,
      firstId: scene.sceneId,
      secondId: next.sceneId,
    });
    setStatus(
      `сцены ${scene.sceneId} и ${next.sceneId} слиты в ${result.scene.sceneId}; ` +
        `идентификатор ${result.archivedId} ушёл в архив; пересобрано ${result.scenes} сцен`,
      "ok"
    );
    await loadScenes();
    await selectScene(result.scene.sceneId);
  } catch (err) {
    error.textContent = String(err);
  }
}

async function toggleCut() {
  const scene = state.activeScene;
  if (!scene) return;
  const error = el("scene-op-error");
  error.textContent = "";
  const enabled = !scene.disabled;
  const reason = enabled ? el("cut-reason").value.trim() : null;
  try {
    const result = await invoke("set_cut", {
      out: state.out,
      sceneId: scene.sceneId,
      enabled,
      reason,
      video: el("video-path").value.trim() || null,
    });
    const state_ = enabled ? "выключена" : "вернуна в обработку";
    setStatus(
      `сцена ${scene.sceneId} ${state_}; выключено сцен: ${result.scenes.length}, ` +
        `времени: ${result.totalMs} мс, кадров сэкономлено: ${result.framesSaved}, ` +
        `токенов представления: ~${result.tokensSaved}`,
      "ok"
    );
    if (result.notRestored && result.notRestored.length) {
      error.textContent = `не восстановлены (нужна исходная запись): ${result.notRestored.join(", ")}`;
    }
    await loadScenes();
    await selectScene(scene.sceneId);
  } catch (err) {
    error.textContent = String(err);
  }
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
    state.scenesOut = out;
    el("scene-count").textContent = scenes.length ? String(scenes.length) : "";
    renderScenes();
    renderTimeline();
    // Запись подключается по ссылке из метаданных: прогон заново не нужен.
    await loadMedia();
    // Слой сцен мог измениться — план «Обработать» пересчитывается.
    await refreshRunPlan();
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
        `<div class="scene${scene.disabled ? " cut" : ""}" data-scene="${scene.sceneId}">` +
        `<div class="scene-head"><span>${scene.tStart.slice(0, 8)} — ${scene.tEnd.slice(0, 8)}</span>` +
        `<span class="time">#${scene.sceneId}</span></div>` +
        (scene.disabled ? `<div class="cut-badge">не распознавать</div>` : "") +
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

// Убрать показанные сцены: они относятся к прежнему результату — другая
// запись или другой каталог (REQ-00022). Шкала остаётся: по ней пойдёт
// предварительная разбивка новой записи.
function clearScenes() {
  state.scenes = [];
  state.activeScene = null;
  state.scenesOut = "";
  el("scene-count").textContent = "";
  renderScenes();
  renderTimeline();
  el("detail-title").textContent = "Сцена";
  el("detail").innerHTML = '<p class="muted">Выбери сцену в списке.</p>';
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

  el("detail-title").textContent = `Сцена #${scene.sceneId}${scene.disabled ? " · не распознавать" : ""}`;
  const frames = await invoke("list_frames", { out: state.out });
  // Кадр создаётся на этапе кадров: после «Анализа сцен» его ещё нет
  // (REQ-00022) — сцена открывается без ошибки, фрагмент ждёт обработки.
  let frame = null;
  try {
    frame = await invoke("read_frame", { out: state.out, frame: scene.frame });
  } catch (err) {
    frame = null;
  }

  el("detail").innerHTML = `
    ${frame ? `
    <div class="frame-wrap" id="frame-wrap">
      <img class="frame" id="frame-img" src="${frame}" alt="Кадр сцены ${scene.sceneId}" />
      <div class="roi-box" id="roi-box" hidden></div>
    </div>` : `
    <p class="empty" id="frame-missing">Кадр сцены ещё не создан — появится после обработки («Обработать»).
      Цветной кадр можно посмотреть ниже.</p>`}
    <div class="block">
      <h3>Текст кадра</h3>
      <div class="ocr-text">${escapeHtml(scene.ocrText || "—")}</div>
    </div>
    ${frame ? `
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
    </div>` : ""}
    <div class="block">
      <h3>Воспроизведение</h3>
      <p class="hint">
        Исходная запись играется как есть: звук включён, перемотка не
        перечитывает файл целиком.
      </p>
      <div class="row">
        <button class="primary" id="scene-play" type="button">Смотреть с начала сцены</button>
      </div>
    </div>
    <div class="block">
      <h3>Реплики</h3>
      <div class="utterances">${
        scene.utterances.length
          ? scene.utterances
              .map(
                (utterance) =>
                  `<div class="utterance" data-time="${utterance.tStart}">` +
                  `<button class="utterance-play" type="button" title="Слушать с начала реплики">▶</button>` +
                  `<span class="who">${escapeHtml(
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
      <h3>Операции со сценой</h3>
      <p class="hint">
        Разбивка — по позиции плеера (или по полю момента), слияние — только
        с соседней сценой без зазора. Идентификатор сцены — её начало в
        миллисекундах, он не меняется.
      </p>
      <div class="field">
        <label for="cut-reason">Причина выключки</label>
        <input id="cut-reason" type="text" placeholder="пауза, шум, не по теме" spellcheck="false" />
      </div>
      <div class="row">
        <button id="scene-split" type="button">Разбить по позиции плеера</button>
        <button id="scene-merge" type="button">Слить со следующей</button>
        <button id="scene-cut" type="button">${scene.disabled ? "Вернуть в обработку" : "Не распознавать"}</button>
      </div>
      <div id="scene-op-error" class="edit-error"></div>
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
        ${frames.length ? `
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
        </div>` : ""}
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
  el("scene-play").addEventListener("click", () => {
    playFrom(parseTimecode(scene.tStart));
  });
  el("scene-split").addEventListener("click", splitActiveScene);
  el("scene-merge").addEventListener("click", mergeWithNext);
  el("scene-cut").addEventListener("click", toggleCut);
  // Реплика — точка старта воспроизведения (REQ-00019): щелчок по строке
  // играет с её начала.
  el("detail")
    .querySelectorAll(".utterance[data-time]")
    .forEach((item) => {
      item.addEventListener("click", () => {
        playFrom(parseTimecode(item.dataset.time));
      });
    });
  // Фрагмент выделяют по кадру — без кадра инструмента нет (REQ-00022).
  if (frame) initRegion(scene);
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
      // Кадр менять не для чего, пока кадры не созданы (REQ-00022).
      frame: el("edit-frame") ? el("edit-frame").value : null,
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
  if (selected) {
    el("video-path").value = selected;
    sourceFieldsChanged();
  }
}

async function pickOut() {
  const selected = await invoke("pick_out_dir");
  if (selected) {
    el("out-path").value = selected;
    sourceFieldsChanged();
  }
}

// Изменились запись или каталог результата: запись подключается к плееру, а
// план «Обработать» пересчитывается (REQ-00022).
async function sourceFieldsChanged() {
  attachPickedVideo();
  await refreshRunPlan();
  // Показанные сцены относятся к прежнему результату — убираются, пока не
  // загружены или не найдены заново: иначе на шкале другой записи остались
  // бы чужие блоки.
  const kept =
    state.layer &&
    state.layer.sameRecording &&
    state.scenesOut === el("out-path").value.trim();
  if (state.scenes.length && !kept) clearScenes();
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
  initPlayer();
  initTimeline();
  el("version").textContent = "pipeline " + (await invoke("pipeline_version"));
  listen("pipeline://progress", onProgress);
  listen("pipeline://finished", onFinished);
  listen("pipeline://failed", onFailed);

  el("run").addEventListener("click", runProcessing);
  el("analyze").addEventListener("click", analyzeScenes);
  // Запись подключается к плееру, как только указаны и она, и каталог
  // результата (REQ-00022).
  el("video-path").addEventListener("change", sourceFieldsChanged);
  el("out-path").addEventListener("change", sourceFieldsChanged);
  el("reload").addEventListener("click", loadScenes);
  el("do-search").addEventListener("click", runSearch);
  el("query").addEventListener("keydown", (event) => {
    if (event.key === "Enter") runSearch();
  });
  el("pick-video").addEventListener("click", pickVideo);
  el("pick-out").addEventListener("click", pickOut);
}

init();

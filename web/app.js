import {
  createSynchronizer,
  formatUptime,
  MAX_EXTRAPOLATION_MS,
  RADIX,
  uptimeAt,
} from "./interpolation.js";

const $ = (id) => document.getElementById(id);
const translations = {
  ru: {
    language: "Язык", about: "Что это?", source: "Исходный код",
    backend: "Исходный код backend", sourceUnavailable: "Адрес исходного кода не настроен",
    title: "Календарь вечности", calendar: "Календарь", connecting: "Подключение",
    current: "Текущее число", lastSnapshot: "Последний снимок:", eternalTime: "Текущее время Вечности",
    calendarAria: "Разряды календаря вечности", utc: "UTC (Гринвич)", unix: "UNIX-время",
    waiting: "Ожидание данных", uptime: "Суммарное время работы сервера",
    sync: "Последняя синхронизация", future: "Будущие события", eventsAria: "Список будущих событий",
    loading: "Загружаем события…", event: "Событие", closeDialog: "Закрыть диалог", close: "Закрыть",
    noConnection: "Нет связи", stale: "Снимок устарел", stopped: "Остановлено",
    staleWarning: "Новый снимок не получен 10 минут: прогноз остановлен.",
    offlineWarning: "Нет связи: показана ограниченная оценка.",
    noData: "Нет данных", retry: "Не удалось получить данные сервера. Повторяем подключение.",
    noTitle: "Без названия", noEvents: "Пока событий нет. Вечность только начинается.",
    eventsError: "Не удалось загрузить события.", what: "Это календарь Вечности. Его смысл не в том чтобы измерять время, а скорее показать, насколько велика и непостижима Вечность.",
    about1: "Принцип работы: на сервере, на одном ядре работает программа, которая по одному перебирает числа от 1 до... очень большого числа. Проверка идёт на контрпримеры к гипотезе Коллатца - задаче с крайне простой формулировкой - мы берём число, и если оно чётное, то делим на 2, если не чётное умножаем на 3 и прибавляем 1. Если повторять операцию, то в конце концов, как утверждает гипотеза, все числа окажутся в цикле 4 -> 2 -> 1. Однако, никто ещё не доказал, что все числа приходят к этому циклу - они могут расти до бесконечности или образовывать другие большие циклы. Именно такие числа и ищет сервер, пропуская заведомо неподходящие варианты (например, чётные и числа вида 4n+1).",
    about2: "Когда перебор доходит до 2^128, то счётчик секунд обновляется и прибавляет 1. При этом перебор не сбрасывается, а ищет контрпримеры дальше, и всякий раз когда число становится становится кратно 2^128, добавляется секунда. Но число 2^128 столь огромно, что 1 секунда пройдёт тогда, когда уже погаснут все звёзды и Вселенная погрузится во тьму. Каждая последующая величина - минуты, часы, дни и т.д. - это 2^128 предыдущей. Это очень много. Смысла описывать то насколько это много нет - лучше для этого подходит график космологических событий справа. Для удобства так же приведены время по Гринвичу и UNIX-время.",
    about3: "При этом реально использовать его для определения времени не стоит - скорость непостоянна, сервер работает не всё время и иногда перезагружается, при нахождении контрпримера сайт полностью остановится (после чего скорее всего больше никогда не заработает снова), а почти все события во Вселенной произойдут ещё до 1 секунды Вечности. Поэтому для удобства все даты Вечности указываются с числом, которое при условии неизменной скорости и непрерывной работе будет проверено.",
    about4: "Если связь с сервером теряется, то числа продолжают обновляется согласно последним полученным данным о скорости перебора. Как только связь восстанавливается - счётчик синхронизируется.",
  },
  en: {
    language: "Language", about: "About", source: "Source code", backend: "Backend source code",
    sourceUnavailable: "Source code address is not configured", title: "Eternity Calendar",
    calendar: "Calendar", connecting: "Connecting", current: "Current number", lastSnapshot: "Last snapshot:",
    eternalTime: "Current Eternity time", calendarAria: "Eternity calendar units", utc: "UTC (Greenwich)",
    unix: "UNIX time", waiting: "Waiting for data", uptime: "Total server uptime",
    sync: "Last synchronization", future: "Upcoming events", eventsAria: "List of upcoming events",
    loading: "Loading events…", event: "Event", closeDialog: "Close dialog", close: "Close",
    noConnection: "Disconnected", stale: "Snapshot is stale", stopped: "Stopped",
    staleWarning: "No new snapshot for 10 minutes: prediction has stopped.",
    offlineWarning: "Disconnected: showing a limited estimate.", noData: "No data",
    retry: "Could not get server data. Retrying connection.", noTitle: "Untitled",
    noEvents: "No events yet. Eternity is just beginning.", eventsError: "Could not load events.",
    what: "This is the Eternity Calendar. Its purpose is not to measure time, but to show how vast and incomprehensible eternity is.",
    about1: "How it works: a program runs on a single server core, checking numbers one by one from 1 up to a very large number. It searches for counterexamples to the Collatz conjecture, a problem with a remarkably simple rule: take a number; if it is even, divide it by 2, and if it is odd, multiply it by 3 and add 1. Repeating this operation is conjectured to eventually bring every number into the 4 -> 2 -> 1 cycle. No one has proved this: numbers might grow without bound or form other, longer cycles. The server searches for such numbers while skipping candidates known not to qualify (for example, even numbers and numbers of the form 4n+1).",
    about2: "Whenever the search reaches 2^128, the Eternity-seconds counter increases by one. The search does not reset; it continues looking for counterexamples, adding a second each time another 2^128 numbers have been checked. 2^128 is so enormous that one Eternity second would pass only after all stars have gone out and the Universe has fallen into darkness. Each next unit—minutes, hours, days, and so on—is 2^128 times the previous one. The cosmological events on the right are a better way to convey that scale. Greenwich time and UNIX time are also shown for reference.",
    about3: "This calendar should not be used to tell real time: the processing speed varies, the server is not always running and may restart, and finding a counterexample would stop the site completely (probably forever). Almost all events in the Universe will happen before even one Eternity second has passed. For context, Eternity dates include the number that would be checked at that point if speed stayed constant and the server ran continuously.",
    about4: "If the server connection is lost, the numbers keep advancing using the latest known processing speed. The counter synchronizes again as soon as the connection is restored.",
  },
};
let language = "ru";
try {
  language = localStorage.getItem("eternity-language") === "en" ? "en" : "ru";
} catch { /* Storage may be disabled; Russian remains the default. */ }
const labelsByLanguage = {
  ru: ["Секунды Вечности", "Минуты Вечности", "Часы Вечности", "Дни Вечности", "Недели Вечности", "Месяцы Вечности", "Годы Вечности", "Эпохи Вечности"],
  en: ["Eternity seconds", "Eternity minutes", "Eternity hours", "Eternity days", "Eternity weeks", "Eternity months", "Eternity years", "Eternity ages"],
};
const labels = labelsByLanguage[language];
const format = (value) => String(value).replace(/\B(?=(\d{3})+(?!\d))/g, " ");
function formatDate(date, utc = false) {
  const get = (part) => date[`${utc ? "getUTC" : "get"}${part}`]();
  const pad = (value) => String(value).padStart(2, "0");
  return `${get("FullYear")}.${pad(get("Month") + 1)}.${pad(get("Date"))} ${
    pad(get("Hours"))
  }:${pad(get("Minutes"))}:${pad(get("Seconds"))}`;
}
const calendar = $("calendar");
const calendarNames = [];
const cells = labels.map((label) => {
  const item = document.createElement("div");
  item.className = "calendar-item";
  const value = document.createElement("span");
  value.className = "calendar-value";
  value.textContent = "—";
  value.setAttribute("aria-label", label);
  const name = document.createElement("span");
  name.className = "calendar-label";
  name.textContent = label;
  calendarNames.push(name);
  item.append(value, name);
  item.setAttribute("role", "group");
  calendar.append(item);
  return value;
});

let state = null;
let receivedAt = 0;
let connected = false;
let frozenUptime = null;
let uptimeSeconds = null;
let uptimeReceivedAt = 0;
const synchronizer = createSynchronizer();

function applyLanguage() {
  const t = translations[language];
  document.documentElement.lang = language;
  const setText = (id, value) => { $(id).textContent = value; };
  $("language-select").value = language;
  $("language-select").setAttribute("aria-label", t.language);
  setText("about-open", t.about);
  setText("title", t.title);
  setText("source-unavailable", t.source);
  setText("source-link", t.source);
  setText("repository-link", t.backend);
  $("source-unavailable").title = t.sourceUnavailable;
  document.querySelector(".topbar nav").setAttribute("aria-label", t.source);
  document.querySelector(".calendar-heading span").textContent = t.eternalTime;
  $("calendar").setAttribute("aria-label", t.calendarAria);
  $("calendar-title").textContent = t.calendar;
  $("current-number").parentElement.querySelector(".label").textContent = t.current;
  $("snapshot-label").textContent = t.lastSnapshot;
  $("calendar").setAttribute("aria-label", t.calendarAria);
  const refs = document.querySelectorAll(".reference .label");
  [t.utc, t.unix, t.uptime].forEach((value, i) => { refs[i].textContent = value; });
  $("events-title").textContent = t.future;
  $("events-list").setAttribute("aria-label", t.eventsAria);
  $("about-title").textContent = t.about;
  const paragraphs = $("about-dialog").querySelectorAll("p");
  [t.what, t.about1, t.about2, t.about3, t.about4].forEach((value, i) => { paragraphs[i].textContent = value; });
  setText("about-close", t.close);
  $("about-open").textContent = t.about;
  $("sync-time").textContent = `${t.sync}: ${state ? formatDate(new Date()) : t.waiting.toLowerCase()}`;
  setText("dialog-close", "×");
  $("dialog-close").setAttribute("aria-label", t.closeDialog);
  calendarNames.forEach((name, i) => { name.textContent = labelsByLanguage[language][i]; });
  if (!state) setText("status-text", t.connecting);
  if ($("events-list").dataset.loaded !== "true") {
    const loading = document.createElement("p");
    loading.className = "empty";
    loading.textContent = t.loading;
    $("events-list").replaceChildren(loading);
  } else {
    updateEvents();
  }
  if (state) render();
}

$("language-select").addEventListener("change", (event) => {
  language = event.target.value;
  try { localStorage.setItem("eternity-language", language); } catch { /* Keep selection in memory. */ }
  applyLanguage();
});

function render() {
  if (!state) return;
  const age = performance.now() - receivedAt;
  const expired = age >= MAX_EXTRAPOLATION_MS;
  if (uptimeSeconds !== null) {
    const uptime = connected
      ? uptimeAt(uptimeSeconds, performance.now() - uptimeReceivedAt)
      : frozenUptime;
    $("uptime").textContent = formatUptime(uptime);
  }
  const result = synchronizer.value(performance.now());
  result.calendar.forEach((value, i) => {
    cells[i].textContent = format(value);
  });
  $("current-number").textContent = format(result.current);
  $("status").classList.toggle(
    "offline",
    !connected || expired || !state.running,
  );
  $("status").hidden = connected && (!expired || !state.running) &&
    state.running;
  const t = translations[language];
  $("status-text").textContent = !connected
    ? t.noConnection
    : expired && state.running
    ? t.stale
    : t.stopped;
  $("prediction-warning").hidden = connected && (!expired || !state.running);
  $("prediction-warning").textContent = expired && state.running
    ? t.staleWarning
    : t.offlineWarning;
}

function validState(data) {
  const decimal = (x) => typeof x === "string" && /^\d+$/.test(x);
  return data && typeof data.instance_id === "string" &&
    data.instance_id.length > 0 && Number.isSafeInteger(data.sequence) &&
    data.sequence >= 0 &&
    decimal(data.current_number) && Array.isArray(data.calendar) &&
    data.calendar.length === labels.length &&
    data.calendar.every((x) => decimal(x) && BigInt(x) < RADIX) &&
    decimal(data.progress) && BigInt(data.progress) < RADIX &&
    typeof data.speed === "number" && Number.isFinite(data.speed) &&
    data.speed >= 0 &&
    typeof data.running === "boolean" && typeof data.utc === "string" &&
    Number.isFinite(Date.parse(data.utc)) &&
    Number.isSafeInteger(data.unix_seconds);
}

async function updateState() {
  try {
    const response = await fetch("/api/state", {
      cache: "no-store",
      signal: AbortSignal.timeout(8000),
    });
    if (!response.ok) throw new Error("state request failed");
    const data = await response.json();
    if (!validState(data)) throw new Error("invalid state");
    $("utc").textContent = formatDate(new Date(data.utc), true);
    const unix = data.unix_seconds;
    const hex = unix < 0
      ? `-0x${(-unix).toString(16).toUpperCase()}`
      : `0x${unix.toString(16).toUpperCase()}`;
    $("unix").textContent = `${format(unix)} (${hex})`;
    connected = true;
    uptimeSeconds = typeof data.total_uptime_seconds === "string" &&
        /^\d+$/.test(data.total_uptime_seconds)
      ? data.total_uptime_seconds
      : null;
    uptimeReceivedAt = performance.now();
    frozenUptime = null;
    $("uptime").textContent = uptimeSeconds === null
      ? translations[language].noData
      : formatUptime(BigInt(uptimeSeconds));
    if (!synchronizer.accept(data, performance.now())) {
      render();
      return;
    }
    $("sync-time").textContent = `${translations[language].sync}: ${formatDate(new Date())}`;
    state = data;
    receivedAt = performance.now();
    connected = true;
    $("authoritative-number").textContent = format(data.current_number);
  } catch {
    if (connected && uptimeSeconds !== null) {
      frozenUptime = uptimeAt(
        uptimeSeconds,
        performance.now() - uptimeReceivedAt,
      );
    }
    connected = false;
    if (!state) {
      $("status").classList.add("offline");
      $("status").hidden = false;
      $("status-text").textContent = translations[language].noConnection;
      $("prediction-warning").textContent = translations[language].retry;
      $("prediction-warning").hidden = false;
    }
  }
  render();
}

function eventDate(value) {
  if (!value) return "";
  const date = new Date(value);
  return Number.isNaN(date.getTime())
    ? String(value)
    : date.toLocaleString(language === "ru" ? "ru-RU" : "en-GB", {
      timeZone: "UTC",
      dateStyle: "medium",
      timeStyle: "short",
    }) + " UTC";
}

const dialog = $("event-dialog");
const aboutDialog = $("about-dialog");
$("about-open").addEventListener("click", () => aboutDialog.showModal());
$("about-close").addEventListener("click", () => aboutDialog.close());
aboutDialog.addEventListener("close", () => $("about-open").focus());
aboutDialog.addEventListener("click", (event) => {
  if (event.target === aboutDialog) aboutDialog.close();
});
let dialogTrigger = null;
dialog.addEventListener("close", () => dialogTrigger?.focus());
$("dialog-close").addEventListener("click", () => dialog.close());
function openEvent(event, trigger) {
  dialogTrigger = trigger;
  $("dialog-title").textContent = String(event.title ?? translations[language].noTitle);
  $("dialog-date").textContent = [
    eventDate(event.start_time),
    eventDate(event.end_time),
  ].filter(Boolean).join(" — ");
  $("dialog-description").textContent = String(event.description ?? "");
  dialog.showModal();
  $("dialog-close").focus();
}

async function updateEvents() {
  const list = $("events-list");
  if (dialog.open) return;
  try {
    const response = await fetch("/api/events", {
      cache: "no-store",
      signal: AbortSignal.timeout(8000),
    });
    if (!response.ok) throw new Error("events request failed");
    const events = await response.json();
    if (!Array.isArray(events)) throw new Error("invalid events");
    if (dialog.open) return;
    const fragment = document.createDocumentFragment();
    for (
      const event of events.slice().sort((a, b) =>
        (Number(a.display_order) || 0) - (Number(b.display_order) || 0)
      )
    ) {
      const article = document.createElement("article");
      article.className = "event";
      const time = document.createElement("time");
      time.textContent = [
        eventDate(event.start_time),
        eventDate(event.end_time),
      ].filter(Boolean).join(" — ");
      const title = document.createElement("h3");
      const button = document.createElement("button");
      button.type = "button";
      button.className = "event-button";
      button.textContent = String(event.title ?? "Без названия");
      button.addEventListener("click", () => openEvent(event, button));
      title.append(button);
      const description = document.createElement("p");
      description.textContent = String(event.description ?? "");
      article.append(time, title, description);
      fragment.append(article);
    }
    if (!events.length) {
      const empty = document.createElement("p");
      empty.className = "empty";
      empty.textContent = translations[language].noEvents;
      fragment.append(empty);
    }
    list.replaceChildren(fragment);
  } catch {
    if (!list.dataset.loaded) {
      list.textContent = translations[language].eventsError;
    }
    return;
  }
  list.dataset.loaded = "true";
}

async function updateConfig() {
  try {
    const response = await fetch("/api/config", {
      cache: "no-store",
      signal: AbortSignal.timeout(8000),
    });
    if (!response.ok) return;
    const config = await response.json();
    for (
      const [id, value] of [["source-link", config.source_url], [
        "repository-link",
        config.repository_url,
      ]]
    ) {
      const link = $(id);
      try {
        const url = new URL(value);
        if (!["http:", "https:"].includes(url.protocol)) {
          throw new Error("invalid protocol");
        }
        link.href = url.href;
        link.hidden = false;
      } catch {
        link.hidden = true;
        link.removeAttribute("href");
      }
    }
    $("source-unavailable").hidden = !$("source-link").hidden ||
      !$("repository-link").hidden;
  } catch { /* Leave unavailable links hidden. */ }
}

async function poll(callback, delay) {
  await callback();
  setTimeout(() => poll(callback, delay), delay);
}
poll(updateState, 1000);
poll(updateEvents, 30000);
updateConfig();
function animate() {
  render();
  requestAnimationFrame(animate);
}
requestAnimationFrame(animate);
applyLanguage();

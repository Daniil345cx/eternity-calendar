/*! SPDX-License-Identifier: AGPL-3.0-only */

import {
  createSynchronizer,
  formatUptime,
  MAX_EXTRAPOLATION_MS,
  RADIX,
  startStateTransport,
  uptimeAt,
} from "./interpolation.js";

const $ = (id) => document.getElementById(id);
const translations = {
  ru: {
    passwordPolicy: "Пароль должен содержать от 10 до 128 символов ASCII.", accountError: "Не удалось выполнить операцию. Попробуйте ещё раз.", registrationError: "Ник занят или данные не подходят.",
    language: "Язык", about: "Что это?", source: "Исходный код",
    sourceUnavailable: "Адрес исходного кода не настроен",
    title: "Календарь Вечности", calendar: "Календарь", connecting: "Подключение",
    current: "Текущее число", lastSnapshot: "Последний снимок:", eternalTime: "Текущее время Вечности",
    calendarAria: "Разряды календаря Вечности", utc: "UTC (Гринвич)", unix: "UNIX-время",
    waiting: "Ожидание данных", uptime: "Суммарное время работы сервера",
    sync: "Последняя синхронизация", future: "Будущие события", eventsAria: "Список будущих событий",
    loading: "Загружаем события…", event: "Событие", closeDialog: "Закрыть диалог", close: "Закрыть",
    noConnection: "Нет связи", stale: "Снимок устарел", stopped: "Остановлено",
    staleWarning: "Новый снимок не получен 5 минут: прогноз остановлен.",
    offlineWarning: "Нет связи: показана ограниченная оценка.",
    noData: "Нет данных", retry: "Не удалось получить данные сервера. Повторяем подключение.",
    noTitle: "Без названия", noEvents: "Пока событий нет. Вечность только начинается.",
    eventsError: "Не удалось загрузить события.", comments: "Комментарии", comment: "Комментарий", commentWarning: "Предупреждение! Комментарии вечны, их нельзя удалить или изменить!", postComment: "Зафиксировать в Вечности", login: "Войти", register: "Создать аккаунт", nickname: "Ник", password: "Пароль", newPassword: "Новый пароль", accountMenu: "Меню аккаунта", logout: "Выйти", changePassword: "Сменить пароль", deleteAccount: "Удалить аккаунт", confirmDelete: "Подтвердить удаление", currentPassword: "Текущий пароль", deletePrompt: "Введите пароль для подтверждения.", deleteConfirm: (name) => `Удалить аккаунт «${name}»? Его комментарии останутся анонимными.`, deleteTitle: "Удаление аккаунта", changePasswordTitle: "Смена пароля", wrongDeletePassword: "Неверный пароль. Аккаунт не удалён.", wrongCurrentPassword: "Текущий пароль неверен.", passwordTooShort: "Новый пароль должен содержать не менее 10 символов.", accountUnavailable: "Ник занят или данные не подходят (пароль от 10 символов).", wrongLogin: "Неверный ник или пароль.", anonymousHint: "Без входа комментарий будет анонимным", published: "Комментарий опубликован.", publishFailed: "Не удалось опубликовать. Проверьте введённые данные.", loadCommentsFailed: "Не удалось загрузить комментарии.", noComments: "Комментариев пока нет.", reply: "Ответить", replyTo: "Ответ пользователю", sendReply: "Отправить ответ", replyFailed: "Не удалось отправить ответ", voteFor: "За", voteAgainst: "Против", rating: "Рейтинг", safetyTitle: "Предупреждение о визуальных эффектах", safetyWarning: "Внимание! На странице используются быстро меняющиеся визуальные элементы (счётчик проверенных чисел), которые могут вызвать дискомфорт или приступы у людей с фотосенситивной эпилепсией", safetySlow: "Да, я эпилептик (1 кадр/сек)", safetyFast: "Нет, я не эпилептик", slowCounter: "Щадящий счётчик (1 кадр/сек)", fastCounter: "Быстрый счётчик", counterAria: "Переключить частоту обновления счётчика", what: "Это календарь Вечности. Его смысл не в том чтобы измерять время, а скорее показать, насколько велика и непостижима Вечность.",
    about1: "Принцип работы: на сервере, на одном ядре работает программа, которая по одному перебирает числа от 1 до... очень большого числа. Проверка идёт на контрпримеры к гипотезе Коллатца - задаче с крайне простой формулировкой - мы берём число, и если оно чётное, то делим на 2, если нечётное умножаем на 3 и прибавляем 1. Если повторять операцию, то в конце концов, как утверждает гипотеза, все числа окажутся в цикле 4 -> 2 -> 1. Однако, никто ещё не доказал, что все числа приходят к этому циклу - они могут расти до бесконечности или образовывать другие большие циклы. Именно такие числа и ищет сервер, пропуская заведомо неподходящие варианты (например, чётные и числа вида 4n+1).",
    about2: "Когда перебор доходит до 2^128, то счётчик секунд обновляется и прибавляет 1. При этом перебор не сбрасывается, а ищет контрпримеры дальше, и всякий раз, когда число становится кратно 2^128, добавляется секунда. Но число 2^128 столь огромно, что 1 секунда пройдёт тогда, когда уже погаснут все звёзды и Вселенная погрузится во тьму. Каждая последующая величина - минуты, часы, дни и т.д. - это 2^128 предыдущей. Это очень много. Смысла описывать то, насколько это много, нет - лучше для этого подходит график космологических событий. Для удобства также приведены время по Гринвичу и UNIX-время.",
    about3: "При этом реально использовать его для определения времени не стоит - скорость непостоянна, сервер работает не всё время и иногда перезагружается, при нахождении контрпримера сайт полностью остановится (после чего скорее всего больше никогда не заработает снова), а почти все события во Вселенной произойдут ещё до 1 секунды Вечности. Поэтому для удобства все даты Вечности указываются с числом, которое при условии неизменной скорости и непрерывной работе будет проверено.",
    about4: "Если связь с сервером теряется, то числа продолжают обновляется согласно последним полученным данным о скорости перебора. Как только связь восстанавливается - счётчик синхронизируется.",
  },
  en: {
    passwordPolicy: "The password must be 10 to 128 ASCII characters.", accountError: "Could not complete the request. Please try again.", registrationError: "Nickname is taken or the details are invalid.",
    language: "Language", about: "About", source: "Source code",
    sourceUnavailable: "Source code address is not configured", title: "Eternity Calendar",
    calendar: "Calendar", connecting: "Connecting", current: "Current number", lastSnapshot: "Last snapshot:",
    eternalTime: "Current Eternity time", calendarAria: "Eternity calendar units", utc: "UTC (Greenwich)",
    unix: "UNIX time", waiting: "Waiting for data", uptime: "Total server uptime",
    sync: "Last synchronization", future: "Upcoming events", eventsAria: "List of upcoming events",
    loading: "Loading events…", event: "Event", closeDialog: "Close dialog", close: "Close",
    noConnection: "Disconnected", stale: "Snapshot is stale", stopped: "Stopped",
    staleWarning: "No new snapshot for 5 minutes: prediction has stopped.",
    offlineWarning: "Disconnected: showing a limited estimate.", noData: "No data",
    retry: "Could not get server data. Retrying connection.", noTitle: "Untitled",
    noEvents: "No events yet. Eternity is just beginning.", eventsError: "Could not load events.", comments: "Comments", comment: "Comment", commentWarning: "Warning! Comments are permanent and cannot be deleted or edited.", postComment: "Commit to Eternity", login: "Sign in", register: "Create account", nickname: "Nickname", password: "Password", newPassword: "New password", accountMenu: "Account menu", logout: "Sign out", changePassword: "Change password", deleteAccount: "Delete account", confirmDelete: "Confirm deletion", currentPassword: "Current password", deletePrompt: "Enter your password to confirm.", deleteConfirm: (name) => `Delete account “${name}”? Its comments will remain anonymous.`, deleteTitle: "Delete account", changePasswordTitle: "Change password", wrongDeletePassword: "Incorrect password. The account was not deleted.", wrongCurrentPassword: "Current password is incorrect.", passwordTooShort: "The new password must be at least 10 characters.", accountUnavailable: "Nickname is taken or the details are invalid (password must be at least 10 characters).", wrongLogin: "Incorrect nickname or password.", anonymousHint: "Comments are anonymous when signed out", published: "Comment published.", publishFailed: "Could not publish. Check the submitted fields.", loadCommentsFailed: "Could not load comments.", noComments: "No comments yet.", reply: "Reply", replyTo: "Reply to", sendReply: "Post reply", replyFailed: "Could not post reply", voteFor: "Upvote", voteAgainst: "Downvote", rating: "Rating", safetyTitle: "Visual effects warning", safetyWarning: "Warning! This page uses rapidly changing visual elements (the checked-number counter), which may cause discomfort or seizures in people with photosensitive epilepsy.", safetySlow: "Yes, I have epilepsy (1 frame/sec)", safetyFast: "No, I do not have epilepsy", slowCounter: "Reduced-motion counter (1 frame/sec)", fastCounter: "Fast counter", counterAria: "Toggle counter update frequency",
    what: "This is the Eternity Calendar. Its purpose is not to measure time, but to show how vast and incomprehensible eternity is.",
    about1: "How it works: a program runs on a single server core, checking numbers one by one from 1 up to a very large number. It searches for counterexamples to the Collatz conjecture, a problem with a remarkably simple rule: take a number; if it is even, divide it by 2, and if it is odd, multiply it by 3 and add 1. Repeating this operation is conjectured to eventually bring every number into the 4 -> 2 -> 1 cycle. No one has proved this: numbers might grow without bound or form other, longer cycles. The server searches for such numbers while skipping candidates known not to qualify (for example, even numbers and numbers of the form 4n+1).",
    about2: "Whenever the search reaches 2^128, the Eternity-seconds counter increases by one. The search does not reset; it continues looking for counterexamples, adding a second each time another 2^128 numbers have been checked. 2^128 is so enormous that one Eternity second would pass only after all stars have gone out and the Universe has fallen into darkness. Each next unit—minutes, hours, days, and so on—is 2^128 times the previous one. The cosmological events on the right are a better way to convey that scale. Greenwich time and UNIX time are also shown for reference.",
    about3: "This calendar should not be used to tell real time: the processing speed varies, the server is not always running and may restart, and finding a counterexample would stop the site completely (probably forever). Almost all events in the Universe will happen before even one Eternity second has passed. For context, Eternity dates include the number that would be checked at that point if speed stayed constant and the server ran continuously.",
    about4: "If the server connection is lost, the numbers keep advancing using the latest known processing speed. The counter synchronizes again as soon as the connection is restored.",
  },
};
const safetyLanguage = navigator.language.toLowerCase().startsWith("ru") ? "ru" : "en";
let language = "ru";
try {
  const savedLanguage = localStorage.getItem("eternity-language");
  language = savedLanguage === "en" || (!savedLanguage && navigator.language.toLowerCase().startsWith("en")) ? "en" : "ru";
} catch { /* Storage may be disabled; Russian remains the default. */ }
const labelsByLanguage = {
  ru: ["Секунды Вечности", "Минуты Вечности", "Часы Вечности", "Дни Вечности", "Недели Вечности", "Месяцы Вечности", "Годы Вечности"],
  en: ["Eternity seconds", "Eternity minutes", "Eternity hours", "Eternity days", "Eternity weeks", "Eternity months", "Eternity years"],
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
let referenceUnix = null;
const synchronizer = createSynchronizer();
const COOKIE_MAX_AGE = 60 * 60 * 24 * 365;
let counterMode = document.cookie.split(";").map((item) => item.trim()).find((item) => item.startsWith("eternity-counter="))?.split("=")[1] || null;
if (counterMode !== "slow" && counterMode !== "fast") counterMode = null;
let lastVisualFrame = 0;
let replyTo = null;
let commentsCache = [];
let localComments = [];
let commentsCursor = null;
let commentsLatestCursor = null;
let commentsDiscoveryBusy = false;
let commentsPages = 0;
let commentsBusy = false;
let commentsRefreshPending = false;
let commentsIncludeNewPending = false;
let commentsObserver = null;
let account = null;
let accountMode = "login";
let voterKey;
try {
  voterKey = localStorage.getItem("eternity-voter-key");
  if (!voterKey) {
    voterKey = crypto.randomUUID().replaceAll("-", "");
    localStorage.setItem("eternity-voter-key", voterKey);
  }
} catch {
  voterKey = crypto.randomUUID().replaceAll("-", "");
}

async function submitCommentVote(comment, direction) {
  const response = await fetch("/api/comments/vote", {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ comment_id: comment.id, voter_key: voterKey, direction }),
  });
  if (!response.ok) throw new Error("vote rejected");
  const result = await response.json();
  if (result.ok !== true || !Number.isSafeInteger(result.upvotes) || result.upvotes < 0 ||
      !Number.isSafeInteger(result.downvotes) || result.downvotes < 0 ||
      (result.direction !== 1 && result.direction !== -1)) throw new Error("invalid vote response");
  comment.upvotes = result.upvotes;
  comment.downvotes = result.downvotes;
  try { localStorage.setItem(`eternity-vote:${comment.id}`, String(result.direction)); } catch { /* Vote still applies on the server. */ }
}

function renderComments() {
  const t = translations[language];
  const list = $("comments-list");
  const byParent = new Map();
  const commentElements = [];
  const pagedIds = new Set(commentsCache.map((comment) => comment.id));
  const allComments = [...commentsCache, ...localComments.filter((comment) => !pagedIds.has(comment.id))];
  const byId = new Map(allComments.map((comment) => [comment.id, comment]));
  for (const comment of allComments) {
    const key = comment.parent_id && byId.has(comment.parent_id) ? comment.parent_id : "";
    if (!byParent.has(key)) byParent.set(key, []);
    byParent.get(key).push(comment);
  }
  const maxIndent = Math.max(0, Math.floor(list.clientWidth / 2));
  const renderBranch = (container) => {
    const stack = (byParent.get("") || []).map((comment) => [comment, 0]).reverse();
    const visited = new Set();
    while (stack.length) {
      const [comment, depth] = stack.pop();
      if (visited.has(comment.id)) continue;
      visited.add(comment.id);
      const thread = document.createElement("article");
      thread.className = "comment-thread";
      if (pagedIds.has(comment.id)) commentElements.push(thread);
      thread.style.marginLeft = `${Math.min(depth * 22, maxIndent)}px`;
      const card = document.createElement("div");
      card.className = "comment-card";
      const meta = document.createElement("div");
      meta.className = "comment-meta";
      const nickname = document.createElement("strong");
      nickname.textContent = comment.nickname;
      const eternal = document.createElement("time");
      eternal.textContent = `${comment.eternity_date}`;
      const utc = document.createElement("time");
      utc.textContent = `${comment.utc_date} UTC`;
      meta.append(nickname, eternal, utc);
      card.append(meta);
      if (comment.parent_id) {
        const target = byId.get(comment.parent_id);
        const label = document.createElement("p");
        label.className = "comment-target";
        label.textContent = `${t.replyTo} ${target?.nickname || "[deleted]"}`;
        card.append(label);
      }
      const body = document.createElement("p");
      body.className = "comment-body";
      body.textContent = comment.message;
      const votes = document.createElement("span");
      votes.className = "comment-votes";
      const currentVote = (() => {
        try { return localStorage.getItem(`eternity-vote:${comment.id}`); } catch { return null; }
      })();
      for (const [direction, mark, count] of [[1, "+", comment.upvotes], [-1, "−", comment.downvotes]]) {
        const vote = document.createElement("button");
        vote.type = "button";
        vote.className = "comment-vote";
        vote.textContent = mark;
        vote.setAttribute("aria-label", `${direction === 1 ? t.voteFor : t.voteAgainst}: ${count}`);
        vote.setAttribute("aria-pressed", currentVote === String(direction) ? "true" : "false");
        vote.addEventListener("click", async () => {
          for (const button of votes.querySelectorAll("button")) button.disabled = true;
          try {
            await submitCommentVote(comment, direction);
            renderComments();
          } catch { /* Leave the existing vote visible on network failure. */ }
          finally { for (const button of votes.querySelectorAll("button")) button.disabled = false; }
        });
        votes.append(vote);
      }
      const score = document.createElement("span");
      score.className = "comment-vote-count";
      score.textContent = String((Number(comment.upvotes) || 0) - (Number(comment.downvotes) || 0));
      score.setAttribute("aria-label", t.rating);
      votes.append(score);
      const reply = document.createElement("button");
      reply.type = "button";
      reply.className = "comment-reply";
      reply.textContent = t.reply;
      reply.addEventListener("click", () => {
        document.querySelectorAll(".inline-reply-form").forEach((form) => form.remove());
        const form = document.createElement("form"); form.className = "inline-reply-form";
        const label = document.createElement("label"); label.textContent = `${t.replyTo} ${comment.nickname}`;
        const textarea = document.createElement("textarea"); textarea.maxLength = 655360; textarea.required = true; textarea.rows = 2;
        textarea.addEventListener("input", () => textarea.setCustomValidity(""));
        const submit = document.createElement("button"); submit.type = "submit"; submit.textContent = t.sendReply;
        submit.addEventListener("click", () => textarea.setCustomValidity(""));
        form.append(label, textarea, submit);
        form.addEventListener("submit", async (event) => {
          event.preventDefault(); submit.disabled = true;
          try {
            const response = await postComment({ parent_id: comment.id, message: textarea.value });
            if (!response.ok) throw new Error("comment rejected");
            addPostedComment(await response.json());
          } catch (error) {
            textarea.setCustomValidity(error.message === "account changed"
              ? (language === "ru" ? "Сессия изменилась. Проверьте аккаунт и попробуйте снова." : "Your session changed. Check your account and try again.")
              : error.message.startsWith("Извините, фильтры вечности") ? error.message : t.replyFailed);
            textarea.reportValidity();
          }
          finally { submit.disabled = false; }
        });
        thread.append(form); textarea.focus();
      });
      card.append(body, votes, reply);
      thread.append(card);
      container.append(thread);
      const children = byParent.get(comment.id) || [];
      for (let i = children.length - 1; i >= 0; i--) stack.push([children[i], depth + 1]);
    }
  };
  list.replaceChildren();
  renderBranch(list);
  if (!allComments.length) {
    const empty = document.createElement("p");
    empty.className = "empty";
    empty.textContent = t.noComments;
    list.append(empty);
  }
  commentsObserver?.disconnect();
  if (commentsCursor !== null && commentsCache.length) {
    const trigger = commentElements[Math.max(0, commentElements.length - 6)];
    if (trigger && typeof IntersectionObserver !== "undefined") {
      commentsObserver = new IntersectionObserver((entries) => {
        if (entries.some((entry) => entry.isIntersecting)) loadMoreComments();
      });
      commentsObserver.observe(trigger);
    }
    const more = document.createElement("button");
    more.type = "button";
    more.className = "comment-reply";
    more.textContent = language === "ru" ? "Загрузить ещё" : "Load more";
    more.addEventListener("click", loadMoreComments);
    list.append(more);
  }
}

function addPostedComment(comment) {
  if (!commentsCache.some((item) => item.id === comment.id) && !localComments.some((item) => item.id === comment.id)) localComments.push(comment);
  renderComments();
}

async function fetchCommentsPage(cursor) {
  const url = cursor === null ? "/api/comments" : `/api/comments?cursor=${encodeURIComponent(cursor)}`;
  const response = await fetch(url, { cache: "no-store" });
  if (!response.ok) throw new Error("comments unavailable");
  const page = await response.json();
  if (!Array.isArray(page.comments) || !(page.next_cursor === null || typeof page.next_cursor === "string")) throw new Error("invalid comments page");
  return page;
}

async function discoverComments() {
  if (commentsDiscoveryBusy) return;
  if (commentsLatestCursor === null) {
    if (!commentsBusy) await updateComments();
    return;
  }
  commentsDiscoveryBusy = true;
  try {
    const response = await fetch(`/api/comments?after=${encodeURIComponent(commentsLatestCursor)}`, { cache: "no-store", signal: AbortSignal.timeout(8000) });
    if (!response.ok) throw new Error("comments unavailable");
    const page = await response.json();
    if (!Array.isArray(page.comments) || typeof page.latest_cursor !== "string" ||
        !(page.next_cursor === null || typeof page.next_cursor === "string")) throw new Error("invalid comments page");
    const known = new Set([...commentsCache, ...localComments].map((comment) => comment.id));
    let added = false;
    for (const comment of page.comments) {
      if (!known.has(comment.id)) { localComments.push(comment); known.add(comment.id); added = true; }
    }
    commentsLatestCursor = page.latest_cursor;
    if (added) renderComments();
  } catch {
    $("comment-status").textContent = translations[language].loadCommentsFailed;
  } finally {
    commentsDiscoveryBusy = false;
  }
}

async function loadMoreComments() {
  if (commentsBusy || commentsCursor === null) return;
  commentsBusy = true;
  try {
    const page = await fetchCommentsPage(commentsCursor);
    const known = new Set(commentsCache.map((comment) => comment.id));
    for (const comment of page.comments) {
      if (!known.has(comment.id)) { commentsCache.push(comment); known.add(comment.id); }
    }
    commentsCursor = page.next_cursor;
    commentsPages++;
    renderComments();
  } catch {
    $("comment-status").textContent = translations[language].loadCommentsFailed;
  } finally {
    commentsBusy = false;
    if (commentsRefreshPending) { const includeNew = commentsIncludeNewPending; commentsRefreshPending = false; commentsIncludeNewPending = false; updateComments(includeNew); }
  }
}

async function updateComments(includeNew = false) {
  if (commentsBusy) { commentsRefreshPending = true; commentsIncludeNewPending ||= includeNew; return; }
  commentsBusy = true;
  try {
    const refreshed = [];
    const known = new Set();
    let cursor = null;
    let pages = 0;
    do {
      const page = await fetchCommentsPage(cursor);
      if (pages === 0 && commentsLatestCursor === null) {
        if (typeof page.latest_cursor !== "string") throw new Error("invalid comments watermark");
        commentsLatestCursor = page.latest_cursor;
      }
      for (const comment of page.comments) {
        if (!known.has(comment.id)) { refreshed.push(comment); known.add(comment.id); }
      }
      cursor = page.next_cursor;
      pages++;
    } while (cursor !== null && pages < Math.max(1, commentsPages + (includeNew && commentsCursor === null ? 1 : 0)));
    commentsCache = refreshed;
    localComments = localComments.filter((comment) => !known.has(comment.id));
    commentsCursor = cursor;
    commentsPages = pages;
    renderComments();
  } catch {
    if (!commentsPages) $("comments-list").textContent = translations[language].loadCommentsFailed;
    else $("comment-status").textContent = translations[language].loadCommentsFailed;
  } finally {
    commentsBusy = false;
    if (commentsRefreshPending) { const includeNew = commentsIncludeNewPending; commentsRefreshPending = false; commentsIncludeNewPending = false; updateComments(includeNew); }
  }
}

function renderAccount() {
  const t = translations[language];
  const bar = $("account-bar");
  bar.replaceChildren();
  if (account) {
    const name = document.createElement("strong"); name.textContent = account;
    const menu = document.createElement("details"); menu.className = "account-menu";
    const summary = document.createElement("summary"); summary.textContent = t.accountMenu;
    const logout = document.createElement("button"); logout.type = "button"; logout.textContent = t.logout;
    logout.addEventListener("click", async () => {
      try {
        const response = await fetch("/api/account/logout", { method: "POST" });
        if (response.ok) { account = null; renderAccount(); }
      } catch { /* Keep the displayed account when logout could not be confirmed. */ }
    });
    const changePassword = document.createElement("button"); changePassword.type = "button"; changePassword.textContent = t.changePassword;
    changePassword.addEventListener("click", () => {
      accountMode = "password";
      $("account-dialog-title").textContent = t.changePasswordTitle;
      $("account-submit").textContent = t.changePassword;
      $("account-nickname").hidden = true; $("account-nickname").required = false;
      $("account-nickname-row").hidden = true;
      $("account-password-label").textContent = t.currentPassword;
      $("account-password").value = ""; $("account-password").autocomplete = "current-password";
      $("new-password-row").hidden = false; $("new-password").value = "";
      $("account-status").textContent = ""; $("account-dialog").showModal();
    });
    const remove = document.createElement("button"); remove.type = "button"; remove.textContent = t.deleteAccount;
    remove.addEventListener("click", async () => {
      if (!confirm(t.deleteConfirm(account))) return;
      accountMode = "delete";
      $("account-dialog-title").textContent = t.deleteTitle;
      $("account-submit").textContent = t.confirmDelete;
      $("account-nickname").hidden = true;
      $("account-nickname").required = false;
      $("account-nickname-row").hidden = false;
      $("account-fixed-nickname").textContent = account;
      $("account-fixed-nickname").hidden = false;
      $("account-password").value = "";
      $("account-password").autocomplete = "current-password";
      $("account-password-label").textContent = t.password;
      $("new-password-row").hidden = true;
      $("account-status").textContent = t.deletePrompt;
      $("account-dialog").showModal();
    });
    menu.append(summary, changePassword, logout, remove); bar.append(name, menu);
  } else {
    for (const [mode, text] of [["login", t.login], ["register", t.register]]) {
      const button = document.createElement("button"); button.type = "button"; button.textContent = text;
      button.addEventListener("click", () => {
        accountMode = mode; $("account-dialog-title").textContent = text; $("account-submit").textContent = text;
        $("account-nickname").hidden = false;
        $("account-nickname").required = true;
        $("account-nickname-row").hidden = false;
        $("account-fixed-nickname").hidden = true;
        $("account-password-label").textContent = t.password;
        $("new-password-row").hidden = true;
        $("account-password").autocomplete = mode === "login" ? "current-password" : "new-password";
      $("account-status").textContent = ""; $("account-dialog").showModal();
      });
      bar.append(button);
    }
    const hint = document.createElement("span"); hint.textContent = t.anonymousHint; bar.append(hint);
  }
}

async function updateAccount() {
  const response = await fetch("/api/account", { cache: "no-store" });
  if (!response.ok) throw new Error("account unavailable");
  const data = await response.json();
  if (data.nickname !== null && typeof data.nickname !== "string") throw new Error("invalid account response");
  account = data.nickname;
  renderAccount();
}

function validNewPassword(password) {
  return password.length >= 10 && password.length <= 128 && /^[\x00-\x7f]+$/.test(password);
}

$("account-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if (!validNewPassword($("account-password").value) || (accountMode === "password" && !validNewPassword($("new-password").value))) {
    $("account-status").textContent = translations[language].passwordPolicy;
    return;
  }
  const url = accountMode === "delete" ? "/api/account/delete" : `/api/account/${accountMode}`;
  const payload = accountMode === "delete" ? { password: $("account-password").value }
    : accountMode === "password" ? { current_password: $("account-password").value, new_password: $("new-password").value }
      : { nickname: $("account-nickname").value, password: $("account-password").value };
  const response = await fetch(url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(payload) });
  if (response.ok) { $("account-dialog").close(); $("account-password").value = ""; $("new-password").value = ""; $("account-nickname").hidden = false; $("account-nickname").required = true; $("account-nickname-row").hidden = false; $("account-fixed-nickname").hidden = true; $("new-password-row").hidden = true; $("account-password-label").textContent = translations[language].password; await updateAccount(); }
  else if (accountMode === "delete") $("account-status").textContent = translations[language].wrongDeletePassword;
  else if (accountMode === "password") $("account-status").textContent = response.status === 403 ? translations[language].wrongCurrentPassword : translations[language].accountError;
  else $("account-status").textContent = accountMode === "register" ? translations[language].registrationError : translations[language].wrongLogin;
});
$("account-dialog").querySelector(".account-dialog-close").addEventListener("click", () => $("account-dialog").close());
updateAccount().catch(() => {});

async function postComment(payload) {
  const expectedAccount = account;
  await updateAccount();
  if (account !== expectedAccount) throw new Error("account changed");
  const response = await fetch("/api/comments", {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ ...payload, expected_nickname: expectedAccount }),
  });
  if (response.status === 401) {
    const body = await response.json().catch(() => null);
    if (body?.error === "account_changed") {
      await updateAccount().catch(() => {});
      throw new Error("account changed");
    }
  }
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    if (typeof body?.error === "string" && body.error.startsWith("Извините, фильтры вечности")) {
      throw new Error(body.error);
    }
  }
  return response;
}

$("comment-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const button = $("comment-form").querySelector('[type="submit"]');
  const status = $("comment-status");
  button.disabled = true;
  try {
    const payload = {
      parent_id: null,
      message: $("comment-message").value,
    };
    const response = await postComment(payload);
    if (!response.ok) throw new Error("comment rejected");
    addPostedComment(await response.json());
    $("comment-message").value = "";
    status.textContent = translations[language].published;
  } catch (error) {
    status.textContent = error.message === "account changed"
      ? (language === "ru" ? "Сессия изменилась. Проверьте аккаунт и попробуйте снова." : "Your session changed. Check your account and try again.")
      : error.message.startsWith("Извините, фильтры вечности") ? error.message : translations[language].publishFailed;
  } finally { button.disabled = false; }
});

function applyLanguage() {
  const t = translations[language];
  const safetyText = translations[safetyLanguage];
  document.documentElement.lang = language;
  document.title = t.title;
  const setText = (id, value) => { $(id).textContent = value; };
  $("safety-title").textContent = safetyText.safetyTitle;
  $("safety-warning").textContent = safetyText.safetyWarning;
  $("safety-slow").textContent = safetyText.safetySlow;
  $("safety-fast").textContent = safetyText.safetyFast;
  $("counter-mode").setAttribute("aria-label", t.counterAria);
  $("account-dialog").querySelector(".account-dialog-close").setAttribute("aria-label", t.close);
  $("account-nickname-row").querySelector("label").textContent = t.nickname;
  $("new-password-row").querySelector("label").textContent = t.newPassword;
  if (accountMode === "login" || accountMode === "register") {
    $("account-dialog-title").textContent = t[accountMode];
    $("account-submit").textContent = t[accountMode];
    $("account-password-label").textContent = t.password;
  }
  if (accountMode === "password") {
    $("account-dialog-title").textContent = t.changePasswordTitle;
    $("account-submit").textContent = t.changePassword;
    $("account-password-label").textContent = t.currentPassword;
  } else if (accountMode === "delete") {
    $("account-dialog-title").textContent = t.deleteTitle;
    $("account-submit").textContent = t.confirmDelete;
    $("account-password-label").textContent = t.password;
  }
  $("comment-status").setAttribute("aria-label", t.comment);
  $("language-select").value = language;
  $("language-select").setAttribute("aria-label", t.language);
  setText("about-open", t.about);
  setText("title", t.title);
  setText("source-unavailable", t.source);
  setText("source-link", t.source);
  $("source-unavailable").title = t.sourceUnavailable;
  document.querySelector(".topbar nav").setAttribute("aria-label", t.source);
  $("counter-mode").textContent = counterMode === "slow" ? t.slowCounter : t.fastCounter;
  $("counter-mode").setAttribute("aria-pressed", String(counterMode === "fast"));
  $("counter-mode").setAttribute("aria-label", t.counterAria);
  document.querySelector(".calendar-heading span").textContent = t.eternalTime;
  $("calendar").setAttribute("aria-label", t.calendarAria);
  $("calendar-title").textContent = t.calendar;
  $("current-number").parentElement.querySelector(".label").textContent = t.current;
  $("snapshot-label").textContent = t.lastSnapshot;
  $("calendar").setAttribute("aria-label", t.calendarAria);
  const refs = document.querySelectorAll(".reference .label");
  [t.utc, t.unix, t.uptime].forEach((value, i) => { refs[i].textContent = value; });
  $("events-title").textContent = t.future;
  $("comments-title").textContent = t.comments;
  $("comment-form").querySelector('label[for="comment-message"]').textContent = t.comment;
  $("comment-form").querySelector(".comment-warning").textContent = t.commentWarning;
  $("comment-form").querySelector('[type="submit"]').textContent = t.postComment;
  $("events-list").setAttribute("aria-label", t.eventsAria);
  $("about-title").textContent = t.about;
  const paragraphs = $("about-dialog").querySelectorAll("p");
  [t.what.replace("не в том чтобы", "не в том, чтобы"), t.about1, t.about2, t.about3, t.about4].forEach((value, i) => { paragraphs[i].textContent = value; });
  $("about-close").setAttribute("aria-label", t.closeDialog);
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
  renderComments();
  renderAccount();
}

$("language-select").addEventListener("change", (event) => {
  language = event.target.value;
  try { localStorage.setItem("eternity-language", language); } catch { /* Keep selection in memory. */ }
  applyLanguage();
  if (!counterMode) {
    $("safety-title").textContent = translations[language].safetyTitle;
    $("safety-warning").textContent = translations[language].safetyWarning;
    $("safety-slow").textContent = translations[language].safetySlow;
    $("safety-fast").textContent = translations[language].safetyFast;
  }
});

function render() {
  if (!state || document.body.classList.contains("safety-pending")) return;
  const now = performance.now();
  if (counterMode === "slow" && now - lastVisualFrame < 1000) return;
  lastVisualFrame = now;
  const age = now - receivedAt;
  const expired = age >= MAX_EXTRAPOLATION_MS;
  if (uptimeSeconds !== null) {
    const uptime = connected
      ? uptimeAt(uptimeSeconds, performance.now() - uptimeReceivedAt)
      : frozenUptime;
    $("uptime").textContent = formatUptime(uptime, language);
  }
  const result = synchronizer.value(performance.now());
  for (let i = 0; i < 7; i++) cells[i].textContent = format(result.calendar[i]);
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
    data.instance_id.length > 0 && (typeof data.sequence === "bigint" || Number.isSafeInteger(data.sequence)) &&
    data.sequence >= 0 &&
    decimal(data.current_number) && Array.isArray(data.calendar) &&
    data.calendar.length === 7 &&
    data.calendar.every((x) => decimal(x) && BigInt(x) < RADIX) &&
    decimal(data.progress) && BigInt(data.progress) < RADIX &&
    typeof data.speed === "number" && Number.isFinite(data.speed) &&
    data.speed >= 0 &&
    typeof data.running === "boolean" && typeof data.utc === "string" &&
    Number.isFinite(Date.parse(data.utc)) &&
    Number.isSafeInteger(data.unix_seconds);
}

function acceptState(data) {
    if (!validState(data)) return false;
    const now = performance.now();
    const duplicate = synchronizer.isDuplicate(data);
    if (!synchronizer.accept(data, now)) {
      if (duplicate) {
        if (referenceUnix === null || data.unix_seconds > referenceUnix) {
          referenceUnix = data.unix_seconds;
          $("utc").textContent = formatDate(new Date(data.utc), true);
          const unix = data.unix_seconds;
          const hex = unix < 0 ? `-0x${(-unix).toString(16).toUpperCase()}` : `0x${unix.toString(16).toUpperCase()}`;
          $("unix").textContent = `${format(unix)} (${hex})`;
        }
        const reported = typeof data.total_uptime_seconds === "string" && /^\d+$/.test(data.total_uptime_seconds)
          ? BigInt(data.total_uptime_seconds) : null;
        const previous = uptimeSeconds === null ? null : connected
          ? uptimeAt(uptimeSeconds, now - uptimeReceivedAt) : frozenUptime;
        const uptime = reported === null ? previous : previous === null || reported > previous ? reported : previous;
        uptimeSeconds = uptime === null ? null : String(uptime);
        uptimeReceivedAt = now;
        frozenUptime = null;
        connected = true;
      }
      render();
      return true;
    }
    $("utc").textContent = formatDate(new Date(data.utc), true);
    const unix = data.unix_seconds;
    referenceUnix = unix;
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
    $("sync-time").textContent = `${translations[language].sync}: ${formatDate(new Date())}`;
    state = data;
    receivedAt = performance.now();
    connected = true;
    $("authoritative-number").textContent = format(data.current_number);
  render();
  return true;
}

function stateFailure() {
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
      button.textContent = String(event.title ?? translations[language].noTitle);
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
    const link = $("source-link");
    try {
      const url = new URL(config.source_url);
      if (!["http:", "https:"].includes(url.protocol)) {
        throw new Error("invalid protocol");
      }
      link.href = url.href;
      link.hidden = false;
    } catch {
      link.hidden = true;
      link.removeAttribute("href");
    }
    $("source-unavailable").hidden = !link.hidden;
  } catch { /* Leave unavailable links hidden. */ }
}

async function poll(callback, delay) {
  let nextRun = performance.now();
  while (true) {
    await callback();
    nextRun += delay;
    const now = performance.now();
    while (nextRun <= now) nextRun += delay;
    await new Promise((resolve) => setTimeout(resolve, nextRun - now));
  }
}
startStateTransport({ onState: acceptState, onFailure: stateFailure });
poll(updateEvents, 30000);
updateComments();
setInterval(discoverComments, 30000);
updateConfig();
const parallaxBackground = document.querySelector(".parallax-background");
let parallaxFrame = 0;
window.addEventListener("scroll", () => {
  if (parallaxFrame) return;
  parallaxFrame = requestAnimationFrame(() => {
    parallaxBackground.style.backgroundPositionY = `${-window.scrollY / 16}px`;
    parallaxFrame = 0;
  });
}, { passive: true });
function animate() {
  render();
  requestAnimationFrame(animate);
}
requestAnimationFrame(animate);
applyLanguage();

function saveCounterMode(mode) {
  counterMode = mode;
  document.cookie = `eternity-counter=${mode}; Max-Age=${COOKIE_MAX_AGE}; Path=/; SameSite=Lax${location.protocol === "https:" ? "; Secure" : ""}`;
  document.documentElement.classList.add("safety-accepted");
  lastVisualFrame = 0;
  $("counter-mode").textContent = mode === "slow" ? translations[language].slowCounter : translations[language].fastCounter;
  $("counter-mode").setAttribute("aria-pressed", String(mode === "fast"));
}

$("counter-mode").addEventListener("click", () => {
  saveCounterMode(counterMode === "fast" ? "slow" : "fast");
});

  if (!counterMode) {
  document.body.classList.add("safety-pending");
  $("safety-dialog").showModal();
  $("safety-dialog").addEventListener("cancel", (event) => event.preventDefault());
  $("safety-slow").focus();
  $("safety-slow").addEventListener("click", () => {
    saveCounterMode("slow");
    document.body.classList.remove("safety-pending");
    $("safety-dialog").close();
  });
  $("safety-fast").addEventListener("click", () => {
    saveCounterMode("fast");
    document.body.classList.remove("safety-pending");
    $("safety-dialog").close();
  });
} else {
  saveCounterMode(counterMode);
}

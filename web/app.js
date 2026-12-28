import { createSynchronizer, RADIX, MAX_EXTRAPOLATION_MS } from './interpolation.js';

const $ = (id) => document.getElementById(id);
const labels = ['Секунды', 'Минуты', 'Часы', 'Дни', 'Недели', 'Месяцы', 'Годы'];
const format = (value) => String(value).replace(/\B(?=(\d{3})+(?!\d))/g, ' ');
const calendar = $('calendar');
const cells = labels.map((label) => {
  const item = document.createElement('div');
  item.className = 'calendar-item';
  const value = document.createElement('span');
  value.className = 'calendar-value';
  value.textContent = '—';
  const name = document.createElement('span');
  name.className = 'calendar-label';
  name.textContent = label;
  item.append(value, name);
  item.setAttribute('role', 'group');
  value.setAttribute('aria-label', label);
  calendar.append(item);
  return value;
});

let state = null;
let receivedAt = 0;
let connected = false;
const synchronizer = createSynchronizer();

function render() {
  if (!state) return;
  const age = performance.now() - receivedAt;
  const live = connected && age <= MAX_EXTRAPOLATION_MS;
  const result = synchronizer.value(performance.now());
  result.calendar.forEach((value, i) => { cells[i].textContent = format(value); });
  const percent = Number(result.progress * 10000n / RADIX) / 100;
  $('progress-value').textContent = `${percent.toFixed(2)} %`;
  $('progress-bar').setAttribute('aria-valuenow', String(percent));
  $('progress-fill').style.width = `${percent}%`;
  $('status').classList.toggle('offline', !live || !state.running);
  $('status-text').textContent = !connected ? 'Нет связи' : !live && state.running ? 'Снимок устарел' : state.running ? 'Идёт проверка' : 'Остановлено';
  $('connection-note').hidden = live;
}

function validState(data) {
  const decimal = (x) => typeof x === 'string' && /^\d+$/.test(x);
  return data && Number.isSafeInteger(data.sequence) && data.sequence >= 0 &&
    typeof data.current_number === 'string' && Array.isArray(data.calendar) && data.calendar.length === 7 &&
    data.calendar.every((x) => decimal(x) && BigInt(x) < RADIX) && decimal(data.progress) && BigInt(data.progress) < RADIX &&
    typeof data.speed === 'number' && Number.isFinite(data.speed) && data.speed >= 0 &&
    typeof data.running === 'boolean' && typeof data.utc === 'string' && Number.isFinite(Date.parse(data.utc)) &&
    typeof data.unix_seconds === 'number' && Number.isFinite(data.unix_seconds);
}

async function updateState() {
  try {
    const response = await fetch('/api/state', { cache: 'no-store', signal: AbortSignal.timeout(8000) });
    if (!response.ok) throw new Error('state request failed');
    const data = await response.json();
    if (!validState(data)) throw new Error('invalid state');
    connected = true;
    $('sync-time').textContent = `Последняя синхронизация: ${new Date().toLocaleString('ru-RU')}`;
    $('utc').textContent = new Date(data.utc).toLocaleString('ru-RU', { timeZone: 'UTC', dateStyle: 'medium', timeStyle: 'medium' });
    $('unix').textContent = `Unix: ${format(data.unix_seconds)}`;
    if (!synchronizer.accept(data, performance.now())) { render(); return; }
    state = data;
    receivedAt = performance.now();
    connected = true;
    $('current').textContent = data.current_number;
    $('speed').textContent = new Intl.NumberFormat('ru-RU', { maximumFractionDigits: 2 }).format(data.speed);
  } catch {
    connected = false;
    if (!state) {
      $('status').classList.add('offline');
      $('status-text').textContent = 'Нет связи';
      $('connection-note').textContent = 'Не удалось получить данные сервера. Повторяем подключение.';
      $('connection-note').hidden = false;
    }
  }
  render();
}

function eventDate(value) {
  if (!value) return '';
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? String(value) : date.toLocaleString('ru-RU', { timeZone: 'UTC', dateStyle: 'medium', timeStyle: 'short' }) + ' UTC';
}

const dialog = $('event-dialog');
const aboutDialog = $('about-dialog');
$('about-open').addEventListener('click', () => aboutDialog.showModal());
$('about-close').addEventListener('click', () => aboutDialog.close());
aboutDialog.addEventListener('close', () => $('about-open').focus());
aboutDialog.addEventListener('click', (event) => { if (event.target === aboutDialog) aboutDialog.close(); });
let dialogTrigger = null;
dialog.addEventListener('close', () => dialogTrigger?.focus());
$('dialog-close').addEventListener('click', () => dialog.close());
function openEvent(event, trigger) {
  dialogTrigger = trigger;
  $('dialog-title').textContent = String(event.title ?? 'Без названия');
  $('dialog-date').textContent = [eventDate(event.start_time), eventDate(event.end_time)].filter(Boolean).join(' — ');
  $('dialog-description').textContent = String(event.description ?? '');
  dialog.showModal();
  $('dialog-close').focus();
}

async function updateEvents() {
  const list = $('events-list');
  if (dialog.open) return;
  try {
    const response = await fetch('/api/events', { cache: 'no-store', signal: AbortSignal.timeout(8000) });
    if (!response.ok) throw new Error('events request failed');
    const events = await response.json();
    if (!Array.isArray(events)) throw new Error('invalid events');
    if (dialog.open) return;
    const fragment = document.createDocumentFragment();
    for (const event of events.slice().sort((a, b) => (Number(a.display_order) || 0) - (Number(b.display_order) || 0))) {
      const article = document.createElement('article');
      article.className = 'event';
      const time = document.createElement('time');
      time.textContent = [eventDate(event.start_time), eventDate(event.end_time)].filter(Boolean).join(' — ');
      const title = document.createElement('h3');
      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'event-button';
      button.textContent = String(event.title ?? 'Без названия');
      button.addEventListener('click', () => openEvent(event, button));
      title.append(button);
      const description = document.createElement('p');
      description.textContent = String(event.description ?? '');
      article.append(time, title, description);
      fragment.append(article);
    }
    if (!events.length) {
      const empty = document.createElement('p');
      empty.className = 'empty';
      empty.textContent = 'Пока событий нет. Вечность только начинается.';
      fragment.append(empty);
    }
    list.replaceChildren(fragment);
  } catch {
    if (!list.dataset.loaded) list.textContent = 'Не удалось загрузить события.';
    return;
  }
  list.dataset.loaded = 'true';
}

async function updateConfig() {
  try {
    const response = await fetch('/api/config', { cache: 'no-store', signal: AbortSignal.timeout(8000) });
    if (!response.ok) return;
    const config = await response.json();
    for (const [id, value] of [['source-link', config.source_url], ['repository-link', config.repository_url]]) {
      const link = $(id);
      try {
        const url = new URL(value);
        if (!['http:', 'https:'].includes(url.protocol)) throw new Error('invalid protocol');
        link.href = url.href;
        link.hidden = false;
      } catch {
        link.hidden = true;
        link.removeAttribute('href');
      }
    }
  } catch { /* Leave unavailable links hidden. */ }
}

async function poll(callback, delay) {
  await callback();
  setTimeout(() => poll(callback, delay), delay);
}
poll(updateState, 1000);
poll(updateEvents, 30000);
updateConfig();
setInterval(render, 100);

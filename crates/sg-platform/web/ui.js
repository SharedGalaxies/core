// States and controls that every page has.

import { fill, h } from './dom.js';

const SLOW_MS = 5000;
/** What each region loads last. */
const loading = new WeakMap();
let ids = 0;

export const newId = () => `u${(ids += 1)}`;

/**
 * Shows that something is loading, then `show(answer)`, or what went wrong and a way to try again.
 * If the region loads something else before that, this leaves it alone, however it ends. Returns
 * whether its answer was shown.
 */
export async function load(region, ask, show, words = 'Loading') {
  const status = h('p', { class: 'loading', role: 'status' }, `${words}…`);
  const isLast = () => loading.get(region) === status;
  loading.set(region, status);
  fill(region, status);
  region.setAttribute('aria-busy', 'true');
  const slow = setTimeout(() => {
    status.textContent = 'This takes longer than usual. Still trying…';
  }, SLOW_MS);
  try {
    const answer = await ask();
    if (!isLast()) return false;
    region.replaceChildren();
    await show(answer);
    return isLast();
  } catch (error) {
    if (!isLast()) return false;
    if (!('status' in error)) console.error(error);
    fill(region, failed(error, () => load(region, ask, show, words)));
    return false;
  } finally {
    clearTimeout(slow);
    if (isLast()) region.removeAttribute('aria-busy');
  }
}

/** An error, in its own words, with a button to try again. */
export function failed(error, retry) {
  const words = 'status' in error ? error.message : 'Something on this page went wrong.';
  return empty(
    'This didn’t load',
    words,
    h('button', { class: 'act', type: 'button', on: { click: retry } }, 'Try again'),
  );
}

export const empty = (title, words, ...actions) =>
  h('div', { class: 'empty' }, h('h3', {}, title), h('p', {}, words), ...actions);

/** Where the outcome of an action is said. */
export function outcome() {
  const element = h('p', { class: 'said', role: 'status' });
  return {
    element,
    clear: () => element.replaceChildren(),
    good: (...words) => {
      element.className = 'said';
      fill(element, ...words);
    },
    bad: (error) => {
      if (!('status' in error)) console.error(error);
      element.className = 'said bad';
      fill(element, 'status' in error ? error.message : 'Something on this page went wrong.');
    },
  };
}

/** Runs `run` once at a time, and says what went wrong. The control keeps focus meanwhile. */
export async function once(control, said, run) {
  if (control.getAttribute('aria-disabled') === 'true') return;
  control.setAttribute('aria-disabled', 'true');
  said?.clear();
  try {
    await run();
  } catch (error) {
    if (!said) throw error;
    said.bad(error);
  } finally {
    control.removeAttribute('aria-disabled');
  }
}

export function button(className, words, said, run) {
  const control = h('button', { class: className, type: 'button' }, words);
  control.addEventListener('click', () => once(control, said, run));
  return control;
}

/** A button that asks before it does what cannot be undone. */
export function twice(words, sure, said, run) {
  const slot = h('span', { class: 'actions' });
  const ask = h('button', { class: 'text-btn', type: 'button' }, words);
  const no = h('button', { class: 'text-btn', type: 'button' }, 'No, keep it');
  const yes = button('act', sure, said, run);
  ask.addEventListener('click', () => {
    fill(slot, yes, no);
    yes.focus();
  });
  no.addEventListener('click', () => {
    fill(slot, ask);
    ask.focus();
  });
  return fill(slot, ask);
}

/** A labelled control with an optional hint. */
export function field(label, control, hint) {
  const id = control.id || newId();
  control.id = id;
  const words = hint ? h('p', { class: 'hint', id: `${id}-hint` }, hint) : null;
  if (words) control.setAttribute('aria-describedby', words.id);
  return h('div', { class: 'field' }, h('label', { for: id }, label), control, words);
}

export const input = (name, properties = {}) => h('input', { name, type: 'text', ...properties });

export function select(name, options, chosen) {
  const control = h('select', { name }, options.map(([value, words]) => h('option', { value }, words)));
  if (chosen !== undefined) control.value = chosen;
  return control;
}

export function check(words, properties = {}) {
  const box = h('input', { type: 'checkbox', ...properties });
  return { box, element: h('label', { class: 'check' }, box, h('span', {}, words)) };
}

/** Labelled checkboxes of which any number can be ticked. */
export function checks(legend, name, options, ticked = []) {
  const boxes = options.map(([value, words]) =>
    check(words, { name, value, checked: ticked.includes(value) }),
  );
  return {
    element: h('fieldset', {}, h('legend', {}, legend), h('div', { class: 'checks' }, boxes.map((box) => box.element))),
    values: () => boxes.filter(({ box }) => box.checked).map(({ box }) => box.value),
  };
}

/** A form that `send(values)` handles. `values` has every named control's trimmed text. */
export function form(parts, words, send) {
  const said = outcome();
  const submit = h('button', { class: 'act go', type: 'submit' }, words);
  const element = h('form', { class: 'form', method: 'post' }, parts, h('div', { class: 'actions' }, submit), said.element);
  element.addEventListener('submit', (event) => {
    event.preventDefault();
    once(submit, said, () => send(values(element), said, element));
  });
  return element;
}

export const values = (element) =>
  Object.fromEntries([...new FormData(element)].map(([name, value]) => [name, String(value).trim()]));

/** A button that opens and closes `panel`, which is only filled once it is wanted. */
export function disclosure(className, words, panel, build) {
  panel.id ||= newId();
  panel.hidden = true;
  const control = h('button', { class: className, type: 'button', 'aria-expanded': 'false', 'aria-controls': panel.id }, words);
  control.addEventListener('click', () => {
    if (panel.hidden) fill(panel, build());
    panel.hidden = !panel.hidden;
    control.setAttribute('aria-expanded', String(!panel.hidden));
  });
  return control;
}

/** Keeps a choice in this browser, if it lets us. */
export const remembered = {
  get(name) {
    try {
      return localStorage.getItem(`sg-${name}`) ?? '';
    } catch {
      return '';
    }
  },
  set(name, value) {
    try {
      localStorage.setItem(`sg-${name}`, value);
    } catch {
      // It is asked again next time.
    }
  },
};

export const count = (number, one, many) => `${number.toLocaleString('en')} ${number === 1 ? one : many}`;

// The window a player sees at a terminal in game. `GET /api/v1/terminal/{surface}` returns the very
// window that an Origin Adapter shows, so the page and the game cannot disagree.

import { address, get } from './api.js';
import { fill, h } from './dom.js';
import { button, load } from './ui.js';

/** Lists hold one string per row, so what stands on the right comes as `Name  [note]`. */
function row(item) {
  const split = /^(.*?) {2}\[(.*)\]$/s.exec(item);
  if (!split) return h('li', {}, h('span', {}, item));
  return h('li', {}, h('span', {}, split[1]), h('span', { class: 'meta' }, split[2]));
}

function draw(open) {
  const list = open.items.length
    ? h('ul', { class: 'rows', tabindex: '0', 'aria-label': open.title }, open.items.map(row))
    : h('p', { class: 'prompt' }, open.prompt);
  const label = (words, go) => words && h('span', { class: go ? 'sbtn go' : 'sbtn' }, words);
  return h(
    'div',
    { class: 'swin shadow' },
    h('div', { class: 'swin-bar' }, h('span', { class: 'swin-title' }, open.title), h('span', { class: 'grip' })),
    h('div', { class: 'swin-list' }, list),
    h('div', { class: 'btns', 'aria-hidden': 'true' }, label(open.cancel_label), label(open.ok_label, true)),
  );
}

/** Draws the window of `surface` into `aside`, and returns a function that brings it up to date. */
export function terminalWindow(aside, surface, caption, query = () => ({})) {
  const region = h('div', { class: 'region' });
  let shown = '';
  fill(aside, h('figure', { class: 'terminal' }, region, h('figcaption', {}, caption)));
  let asking = null;
  let again = false;
  /** Asks one question at a time. If another comes up meanwhile, that is asked next, and whoever
      waits gets the answer to the last one. */
  const ask = () => {
    again = true;
    asking ??= latest();
    return asking;
  };
  async function latest() {
    try {
      for (;;) {
        again = false;
        try {
          const open = await get(address(`/api/v1/terminal/${surface}`, query()));
          if (!again) return open;
        } catch (error) {
          if (!again) throw error;
        }
      }
    } finally {
      asking = null;
    }
  }
  const show = (open) => {
    const next = JSON.stringify(open);
    if (next === shown) return;
    shown = next;
    const top = region.querySelector('.rows')?.scrollTop ?? 0;
    const focused = region.contains(document.activeElement);
    fill(region, draw(open));
    const rows = region.querySelector('.rows');
    if (rows) rows.scrollTop = top;
    if (rows && focused) rows.focus({ preventScroll: true });
  };
  const start = () => load(region, ask, (open) => {
    // The region is empty now, whatever was shown before.
    shown = '';
    show(open);
  });
  start();
  return async () => {
    try {
      show(await ask());
    } catch (error) {
      if (!shown) return;
      shown = '';
      fill(region, h('div', { class: 'tool' }, h('p', {}, error.message), button('act', 'Try again', null, start)));
    }
  };
}

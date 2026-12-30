// Uses the directory while some answers of the Platform take longer than others, in the order that
// goes wrong. Every answer here is invented and arrives when this says so.
// Usage: node late_answers.mjs <folder of web/> <address>

import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

import { nothingBroke, open, until } from './browser.mjs';

const [folder, base] = process.argv.slice(2);
const markup = `${readFileSync(`${folder}/communities.html`, 'utf8')}
  <span id="inbox-count"></span><div id="notices"></div>`;

const at = (id) => document.getElementById(id);
const names = () => at('listings').querySelectorAll('h3').map((name) => name.textContent);
const moreButton = () => at('more').querySelector('button');
/** Long enough for whatever an answer sets off. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 30));

/** Questions about lists and windows that nobody has answered yet, in the order they were asked. */
let waiting = [];

/** Waits for the next question that `fits`, and returns how to answer it. */
async function asked(what, fits) {
  const found = await until(`asking for ${what}`, () => waiting.find(({ url }) => fits(url)));
  waiting = waiting.filter((one) => one !== found);
  return found;
}
const list = (what, q, before = null) =>
  asked(what, ({ pathname, searchParams }) =>
    pathname === '/api/v1/communities' && (searchParams.get('q') ?? '') === q && searchParams.get('before') === before);
const terminal = (tag) =>
  asked(`the window for "${tag}"`, ({ pathname, searchParams }) =>
    pathname.startsWith('/api/v1/terminal/') && (searchParams.get('tag') ?? '') === tag);
const questions = (path) => waiting.filter(({ url }) => url.pathname.startsWith(path)).length;

const listing = (name) => ({
  slug: name,
  name,
  blurb: '',
  tags: [],
  posted_by: { handle: 'mirren', name: 'Mirren' },
  detail: { kind: 'guild', chapters: [], members: 0 },
});
const page = (listed, next) => [listed.map(listing), next ? { 'sg-next-before': next } : {}];
const inGame = (title) => [{ title, items: [title], prompt: '', ok_label: 'OK', cancel_label: 'Cancel' }];

function visit(address) {
  open(base, '', address, markup);
  waiting = [];
  const { fetch } = globalThis;
  globalThis.fetch = (path, options) => {
    const url = new URL(path, base);
    if (!/^\/api\/v1\/(communities|terminal)/.test(url.pathname)) return fetch(path, options);
    return new Promise((resolve, reject) => {
      waiting.push({
        url,
        answer: async ([body, headers = {}]) => {
          resolve(new Response(JSON.stringify(body), { headers }));
          await settle();
        },
        fail: async () => {
          reject(new TypeError('the network is gone'));
          await settle();
        },
      });
    });
  };
  return import(`${pathToFileURL(`${folder}/communities.js`)}?visit=${address}`);
}

function search(q) {
  at('filters').elements.q.value = q;
  at('filters').act('submit');
}

// ------------------------------------------------------- A page of an older list

await visit('/communities');
await (await list('the first list', '')).answer(page(['one', 'two'], 'cursor-1'));
assert.deepEqual(names(), ['one', 'two']);
moreButton().act('click');
await (await list('its second page', '', 'cursor-1')).answer(page(['three'], 'cursor-2'));
assert.deepEqual(names(), ['one', 'two', 'three']);

// The third page is on its way when somebody searches. It belongs nowhere any more.
moreButton().act('click');
const late = await list('its third page', '', 'cursor-2');
search('drum');
assert.equal(moreButton(), null, 'nothing continues a list that is going away');
const drum = await list('the search', 'drum');
await late.answer(page(['four']));
assert.equal(names().includes('four'), false);
await drum.answer(page(['drummers'], 'cursor-d'));
assert.deepEqual(names(), ['drummers']);
assert.ok(moreButton());

// The same after the newer list is there. The older page is its list's last, and must not take the
// newer one's button away.
moreButton().act('click');
const later = await list('more drummers', 'drum', 'cursor-d');
search('flute');
await (await list('the next search', 'flute')).answer(page(['flutists'], 'cursor-f'));
await later.answer(page(['more drummers']));
assert.deepEqual(names(), ['flutists']);
assert.ok(moreButton(), 'the newer list still goes on');
// It goes on from its own cursor, with its own filters.
moreButton().act('click');
const failing = await list('more flutists', 'flute', 'cursor-f');

// An older page that fails says nothing about the newer list either.
search('horn');
await (await list('one more search', 'horn')).answer(page(['hornists'], 'cursor-h'));
await failing.fail();
assert.deepEqual(names(), ['hornists']);
assert.equal(at('more').textContent, 'More');

// ---------------------------------------------------- A whole list that is late

search('old');
const old = await list('an old list', 'old');
search('new');
const fresh = await list('a new list', 'new');
await fresh.answer(page(['new'], 'cursor-n'));
assert.deepEqual(names(), ['new'], 'shown without waiting for the old one');
assert.equal(at('listings').hasAttribute('aria-busy'), false);
await old.answer(page(['old']));
assert.deepEqual(names(), ['new']);
assert.ok(moreButton());
search('old');
const broken = await list('an old list', 'old');
search('new');
const again = await list('a new list', 'new');
await broken.fail();
assert.ok(at('listings').hasAttribute('aria-busy'), 'the new one is still on its way');
await again.answer(page(['new again']));
assert.deepEqual(names(), ['new again']);

// The filters can also change before the page has its first list.
await visit('/communities?q=first');
const first = await list('the first list', 'first');
search('second');
await (await list('the second list', 'second')).answer(page(['second'], 'cursor-s'));
await first.answer(page(['first']));
assert.deepEqual(names(), ['second']);
assert.ok(moreButton());
assert.match(at('post').textContent, /Sign in/, 'and the rest of the page is there');

// --------------------------------------------------------- The window in game

// It is still loading while somebody goes through the tabs. The last tab is the one it shows.
const inWindow = () => at('terminal').querySelector('.swin-title')?.textContent;
const tab = (tag) => at('tabs').children.find((one) => one.getAttribute('data-tag') === tag).act('click');
const everything = await terminal('');
tab('crafting');
tab('pvp');
await settle();
assert.equal(questions('/api/v1/terminal/'), 0, 'one question at a time');
await everything.answer(inGame('Everything'));
await (await terminal('pvp')).answer(inGame('PvP'));
assert.equal(inWindow(), 'PvP');
assert.equal(questions('/api/v1/terminal/'), 0, 'the tab in between was never needed');

// The same once it has been shown, and if the older question fails.
tab('crafting');
const crafting = await terminal('crafting');
tab('');
await crafting.fail();
assert.equal(inWindow(), 'PvP');
await (await terminal('')).answer(inGame('Everything'));
assert.equal(inWindow(), 'Everything');

// A window that broke comes back as it was, also with the same answer as before.
tab('pvp');
await (await terminal('pvp')).fail();
const retry = at('terminal').querySelector('button');
assert.equal(retry.textContent, 'Try again');
retry.act('click');
await (await terminal('pvp')).answer(inGame('Everything'));
assert.equal(inWindow(), 'Everything');
nothingBroke();
process.exit(0);

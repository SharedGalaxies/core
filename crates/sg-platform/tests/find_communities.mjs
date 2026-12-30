// Looks around in the directory as somebody does who came by a link to a galaxy's own interest.
// Usage: node find_communities.mjs <folder of web/> <address>

import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

import { nothingBroke, open, until } from './browser.mjs';

const [folder, base] = process.argv.slice(2);
const HARBOR = 'lowlight/harbor-days';

const markup = `${readFileSync(`${folder}/communities.html`, 'utf8')}
  <span id="inbox-count"></span><div id="notices"></div>`;
let visits = 0;

/** Opens the page as a new visit and waits for its list. */
async function visit(address) {
  open(base, '', address, markup);
  visits += 1;
  await import(`${pathToFileURL(`${folder}/communities.js`)}?visit=${visits}`);
  await settled();
}

const at = (id) => document.getElementById(id);
const settled = () =>
  until('loading the list', () => at('tabs').childElementCount && !at('listings').hasAttribute('aria-busy'));
const names = () => at('listings').querySelectorAll('h3').map((name) => name.textContent);
const tab = () => at('tabs').querySelector('[aria-selected="true"]').textContent;
const address = () => `${location.pathname}${location.search}`;
const wanted = (name) => new URLSearchParams(location.search).get(name);
const inGame = (what, fits) => until(what, () => fits(at('terminal').textContent));
async function pick(name, value) {
  const control = at('filters').elements[name];
  control.value = value;
  control.act('input');
  await until('asking again', () => wanted(name) === (value || null));
  await settled();
}

// The interest that brought someone here is kept, named, and narrows both the list and the window.
await visit(`/communities?tag=${encodeURIComponent(HARBOR)}`);
assert.deepEqual(names(), ['Harbor fair']);
assert.equal(wanted('tag'), HARBOR);
assert.equal(tab(), 'Lowlight: Harbor days');
assert.match(at('picked').textContent, /^Only Lowlight: Harbor days/);
await inGame('narrowing the window', (text) => text.includes('Harbor fair') && !text.includes('Tide fair'));

// It survives another filter, and the address it leaves behind brings the same page again.
await pick('kind', 'guild');
assert.equal(wanted('tag'), HARBOR);
assert.deepEqual(names(), ['Harbor fair']);
await visit(address());
assert.equal(at('filters').elements.kind.value, 'guild');
assert.equal(wanted('tag'), HARBOR);
assert.deepEqual(names(), ['Harbor fair']);
await pick('kind', '');

// Another tab leaves it, and its own tab is the way back.
const tabs = (label) => at('tabs').children.find((one) => one.textContent === label);
tabs('Crafting').act('click');
await settled();
assert.equal(wanted('tag'), 'crafting');
assert.deepEqual(names(), ['Makers', 'Harbor fair']);
assert.equal(at('picked').textContent, '');
tabs('Lowlight: Harbor days').act('click');
await settled();
assert.deepEqual(names(), ['Harbor fair']);

// "Clear" takes it away everywhere.
at('picked').querySelector('button').act('click');
await settled();
assert.equal(address(), '/communities');
assert.equal(tab(), 'All');
assert.equal(tabs('Lowlight: Harbor days'), undefined);
assert.equal(at('picked').textContent, '');
assert.deepEqual(names(), ['Crawl', 'Makers', 'Tide fair', 'Harbor fair']);
// In game, that is the choice of an interest.
await inGame('widening the window', (text) => text.includes('City building'));

// Two galaxies can call different things the same, and a tag that cannot be is dropped.
await visit('/communities?tag=tidewater/harbor-days');
assert.deepEqual(names(), ['Tide fair']);
for (const never of ['nowhere/harbor-days', 'lowlight/', 'lowlight/<b>', 'gambling']) {
  await visit(`/communities?tag=${encodeURIComponent(never)}`);
  assert.equal(address(), '/communities');
  assert.equal(names().length, 4);
}

// A Discord is found on the galaxies it is for.
await visit('/communities?galaxy=tidewater');
assert.deepEqual(names(), ['Crawl']);
assert.equal(wanted('galaxy'), 'tidewater');
assert.match(at('listings').textContent, /Tidewater/);

// People who want to be found, by the same interest.
await visit(`/communities?kind=people&tag=${encodeURIComponent(HARBOR)}`);
assert.deepEqual(names(), ['mirren']);
const [name, ...interests] = at('listings').querySelectorAll('a').filter((link) => link.textContent !== 'See Passport');
assert.equal(name.getAttribute('href'), '/passport/mirren');
assert.deepEqual(interests.map((link) => link.textContent), ['Lowlight: Harbor days', 'Crafting']);
assert.equal(interests[0].getAttribute('href'), `/communities?kind=people&tag=${encodeURIComponent(HARBOR)}`);
await pick('galaxy', 'tidewater');
assert.deepEqual(names(), ['Nobody found']);
await pick('galaxy', '');

// A slow answer to an older question never replaces a newer one.
const { fetch } = globalThis;
globalThis.fetch = async (path, options) => {
  if (path.startsWith('/api/v1/people')) await new Promise((resolve) => setTimeout(resolve, 200));
  return fetch(path, options);
};
at('picked').querySelector('button').act('click');
const kind = at('filters').elements.kind;
kind.value = 'discord';
kind.act('input');
await until('showing the newer answer', () => names().includes('Crawl'));
await new Promise((resolve) => setTimeout(resolve, 400));
assert.deepEqual(names(), ['Crawl']);
nothingBroke();
process.exit(0);

// Hosts a night on the Spaces page as its scheduler would: looks at the dates, adds one and cancels
// it again.
// Usage: node host_a_night.mjs <folder of web/> <address> <cookie> <date>

import { strict as assert } from 'node:assert';
import { pathToFileURL } from 'node:url';

import { nothingBroke, open, until } from './browser.mjs';

const [folder, base, cookie, date] = process.argv.slice(2);

const places = ['spaces', 'stale', 'changes', 'hosting', 'terminal', 'inbox-count', 'notices'];
const markup = places.map((id) => `<div id="${id}"></div>`).join('');
open(base, cookie, '/spaces', `${markup}<select id="playing"><option value=""></option></select>`);

const hosting = document.getElementById('hosting');
const cancels = () => hosting.all(({ tag, textContent }) => tag === 'button' && textContent === 'Cancel it');
const stored = async () => (await (await fetch('/api/v1/spaces/cantina')).json()).dates.length;

await import(pathToFileURL(`${folder}/spaces.js`));
const tool = await until('offering the panel', () => hosting.querySelector('details'));
assert.match(tool.textContent, /^Host a night/);
tool.open = true;
tool.dispatchEvent(new Event('toggle'));
await until('showing that there are no dates', () => tool.textContent.includes('No dates yet.'));

await until('showing what the room needs', () => tool.textContent.includes('What it needs'));
assert.match(tool.textContent, /Nobody knows until the room has run once\./);
assert.match(tool.textContent, /Lowlight doesn’t let its players in\./);

const form = tool.querySelector('form');
form.all((element) => element.getAttribute('name') === 'date')[0].value = date;
form.dispatchEvent(new Event('submit', { cancelable: true }));
await until('adding a date', () => tool.textContent.includes('Added. 1 date is on the bill.'));
await until('showing the date', () => cancels().length === 1);
assert.equal(await stored(), 1);

cancels()[0].dispatchEvent(new Event('click'));
await until('cancelling the date', () => tool.textContent.includes('Cancelled.'));
assert.equal(cancels().length, 0);
assert.equal(await stored(), 0);
nothingBroke();
process.exit(0);

// Looks at a room that both the galaxy and the game lack something for, in the list and in the panel
// of the hosts.
// Usage: node missing_support.mjs <folder of web/> <address> <cookie>

import { strict as assert } from 'node:assert';
import { pathToFileURL } from 'node:url';

import { nothingBroke, open, until } from './browser.mjs';

const [folder, base, cookie] = process.argv.slice(2);

const places = ['spaces', 'stale', 'changes', 'hosting', 'terminal', 'inbox-count', 'notices'];
const markup = places.map((id) => `<div id="${id}"></div>`).join('');
open(base, cookie, '/spaces', `${markup}<select id="playing"><option value=""></option></select>`);
localStorage.setItem('sg-playing-from', 'lowlight');

await import(pathToFileURL(`${folder}/spaces.js`));
const room = await until('listing the room', () => document.getElementById('space-theatre'));
await until('naming what the galaxy lacks', () => room.textContent.includes('Your galaxy doesn’t support'));
assert.match(room.textContent, /doesn’t support what this room needs yet: sg\.server\.script\.dance\.v1, sg\.shared\.assets\.stage\.v1\./);
assert.match(room.textContent, /Your game also needs the right version of sg\.shared\.assets\.classic_base\.v1\./);
assert.match(room.textContent, /Not available/);

const hosting = document.getElementById('hosting');
const tool = await until('offering the panel', () => hosting.querySelector('details'));
const control = tool.all((element) => element.getAttribute('name') === 'space')[0];
control.value = 'theatre';
tool.open = true;
tool.dispatchEvent(new Event('toggle'));
await until('showing what the room needs', () => tool.textContent.includes('What it needs'));
assert.match(
  tool.textContent,
  /Lowlight doesn’t support sg\.server\.script\.dance\.v1, sg\.shared\.assets\.stage\.v1\. Its players also need the right version of sg\.shared\.assets\.classic_base\.v1\./,
);
assert.match(
  tool.textContent,
  /Tidewater doesn’t support sg\.server\.script\.dance\.v1, sg\.shared\.assets\.stage\.v1, and doesn’t let its players in\. Its players also need/,
);

assert.match(
  tool.textContent,
  /Emberwake doesn’t let its players in\. Its players also need the right version of sg\.shared\.assets\.classic_base\.v1\./,
);

// The needs of a guild's room are not for everyone, and that breaks nothing.
control.value = 'den';
control.dispatchEvent(new Event('change'));
await until('saying who sees it', () => tool.textContent.includes('Only its hosts and its guild see what this room needs.'));
nothingBroke();
process.exit(0);

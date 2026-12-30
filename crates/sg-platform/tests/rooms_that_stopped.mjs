// A creator whose invitation ended looks at the room they made, which stopped with it, and at the list
// where everybody sees it.
// Usage: node rooms_that_stopped.mjs <folder of web/> <address> <cookie>

import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

import { nothingBroke, open, until } from './browser.mjs';

const [folder, base, cookie] = process.argv.slice(2);

async function visit(address, page) {
  const html = readFileSync(`${folder}/${page}.html`, 'utf8');
  open(base, cookie, address, `<div id="inbox-count"></div><div id="notices"></div>${html}`);
  await import(pathToFileURL(`${folder}/${page}.js`));
}

const row = () => document.body.all((element) => element.tag === 'li' && element.id.startsWith('space-'))[0];
const controls = () => row().all((element) => ['a', 'button'].includes(element.tag)).map((control) => control.textContent);

await visit('/my-spaces', 'my-spaces');
await until('showing the room', row);
assert.match(document.body.textContent, /You can still delete what you made\./);
assert.match(row().textContent, /Stopped/);
assert.deepEqual(controls(), ['Link and history', 'Delete']);

await visit('/spaces', 'spaces');
await until('listing the room', row);
assert.match(row().textContent, /The Quiet Table/);
assert.match(row().textContent, /Closed right now/);
assert.deepEqual(controls(), [], 'a room without dates has nothing to be told about');
nothingBroke();
process.exit(0);

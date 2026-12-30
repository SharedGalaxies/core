// Makes a room, watches which galaxies can join, starts it, changes it, stops it and deletes it.
// Usage: node make_a_room.mjs <folder of web/> <address> <cookie>

import { strict as assert } from 'node:assert';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

import { nothingBroke, open, until } from './browser.mjs';

const [folder, base, cookie] = process.argv.slice(2);

let visits = 0;
/** Opens a page with its own script, which runs anew each time. */
async function visit(address, page) {
  const html = readFileSync(`${folder}/${page}.html`, 'utf8');
  open(base, cookie, address, `<div id="inbox-count"></div><div id="notices"></div>${html}`);
  await import(`${pathToFileURL(`${folder}/${page}.js`)}?${(visits += 1)}`);
}

const on = (id) => document.getElementById(id);
const named = (name) => on('make').all((element) => element.getAttribute('name') === name)[0];
const press = (words) => {
  const control = document.body.all((element) => element.tag === 'button' && element.textContent === words)[0];
  assert.ok(control, `no button “${words}”`);
  control.act('click');
};
const row = () => document.body.all((element) => element.tag === 'li' && element.id.startsWith('space-'))[0];
const rowSays = (words) => () => row()?.textContent.includes(words);

await visit('/my-spaces', 'my-spaces');
await until('offering to make a room', () => on('spaces').textContent.includes('No rooms yet'));

await visit('/create-space', 'create-space');
await until('showing the form', () => named('name'));
await until('asking the galaxies', () => on('verdict').textContent === '1 of 4 galaxies can join.');
assert.match(on('preview').textContent, /Lowlight can enter\./);
assert.match(on('preview').textContent, /Tidewater doesn’t let its players in\./);

const lounge = on('make').all((element) => element.getAttribute('value') === 'sg.server.script.lounge.v1')[0];
lounge.checked = true;
lounge.act('change');
await until('naming what is missing', () => on('preview').textContent.includes('sg.shared.assets.cards.v1, for sg.server.script.cards.v1'));
assert.match(on('preview').textContent, /Tidewater doesn’t support [^.]*sg\.server\.script\.cards\.v1/);
assert.match(on('verdict').textContent, /1 of 4 galaxies/);

named('name').value = 'The Quiet Table';
named('blurb').value = 'Cards after dark.';

// A number that is missing holds the form up only while its module is picked.
const price = on('make').all((element) => element.getAttribute('type') === 'number')[0];
assert.equal(price.getAttribute('step'), '0.5');
price.value = '';
assert.equal(on('make').querySelector('form').submit(), false);
lounge.checked = false;
lounge.act('change');
assert.equal(price.closest('fieldset').hidden, true);
assert.equal(on('make').querySelector('form').reportValidity(), true);
lounge.checked = true;
lounge.act('change');
assert.equal(on('make').querySelector('form').reportValidity(), false);
price.value = '7';

const greeting = on('make').all((element) => element.getAttribute('value') === 'Hi')[0];
greeting.value = 'Far too long to be a greeting';
greeting.act('input');
await until('refusing the option', () => on('verdict').textContent.includes('up to 20 characters'));
greeting.value = 'Hallo';
greeting.act('input');
// Nobody has to have a module that is there for some.
const some = lounge.closest('li').all((element) => element.getAttribute('type') === 'checkbox')[1];
assert.equal(some.checked, false);
some.checked = true;
some.act('input');
await until('needing it of nobody', () => on('preview').textContent.includes('sg.server.script.lounge.v1, only for those who have it'));
assert.doesNotMatch(on('preview').textContent, /doesn’t support [^.]*sg\.server/);
await until('taking it back', () => on('verdict').textContent.includes('can join'));
const access = named('access');
assert.deepEqual(access.options.map((option) => option.getAttribute('value')), ['public', 'link', 'guild the-long-table']);
access.value = 'link';
access.act('change');
assert.ok(on('make').querySelector('form').submit());
await until('leaving the form', () => location.pathname === '/my-spaces');

await visit('/my-spaces', 'my-spaces');
await until('running the room', rowSays('Open now'));
assert.match(row().textContent, /The Quiet Table/);
assert.match(row().textContent, /Only its link leads there\./);
press('Link and history');
const link = row().all((element) => element.tag === 'a' && element.textContent.includes('/enter?space='))[0];
assert.ok(link, 'there is a link to send');
assert.match(row().textContent, /Started by you/);

await visit(link.getAttribute('href'), 'enter');
await until('showing the room', () => on('enter').textContent.includes('The Quiet Table'));
const uri = on('enter').all((element) => element.getAttribute('name') === 'link')[0];
assert.match(uri.value, /^sharedgalaxies:\/\/enter\?platform=/);

// Somebody looks at two galaxies in a row, and the first answer comes last.
const { fetch } = globalThis;
const late = new Map();
globalThis.fetch = (path, options) => {
  const galaxy = new URL(path, base).searchParams.get('galaxy');
  if (!galaxy) return fetch(path, options);
  return new Promise((resolve, reject) => {
    late.set(galaxy, { resolve: (entry) => resolve(new Response(JSON.stringify({ access: { kind: 'public' }, entry }))), reject });
  });
};
const settle = () => new Promise((resolve) => setTimeout(resolve, 30));
const playing = on('enter').all((element) => element.getAttribute('name') === 'galaxy')[0];
assert.equal(playing.options.length, 5, 'every open galaxy can be picked');
const pick = async (galaxy) => {
  playing.value = galaxy;
  playing.act('change');
  await until(`asking about ${galaxy}`, () => late.has(galaxy));
};
await pick('lowlight');
await pick('tidewater');
late.get('tidewater').resolve({ kind: 'not_approved' });
await until('showing the last galaxy', () => on('enter').textContent.includes('doesn’t let its players into this room'));
late.get('lowlight').resolve({ kind: 'can_enter' });
await settle();
assert.match(on('enter').textContent, /doesn’t let its players into this room/);
assert.doesNotMatch(on('enter').textContent, /Your galaxy can join/);
// Nor does one that fails too late say anything, or one about a galaxy when none is picked any more.
late.clear();
await pick('lowlight');
await pick('tidewater');
playing.value = '';
playing.act('change');
late.get('lowlight').reject(new TypeError('the network is gone'));
late.get('tidewater').resolve({ kind: 'not_approved' });
await settle();
assert.match(on('enter').textContent, /Your galaxy decides whether its players may enter/);
assert.doesNotMatch(on('enter').textContent, /cannot be reached/);
globalThis.fetch = fetch;

const id = new URL(location).searchParams.get('space');
await visit(`/create-space?space=${id}`, 'create-space');
await until('showing the room again', () => named('name'));
assert.equal(named('name').value, 'The Quiet Table');
assert.equal(named('access').value, 'link');
assert.ok(on('make').all((element) => element.getAttribute('value') === 'Hallo').length, 'it keeps the option');
assert.ok(on('make').all((element) => element.getAttribute('value') === '7').length, 'and the other one');
const kept = on('make').all((element) => element.getAttribute('value') === 'sg.server.script.lounge.v1')[0];
assert.ok(kept.closest('li').all((element) => element.getAttribute('type') === 'checkbox')[1].checked, 'and that it is for some');
named('scene').value = 'bunker';
press('Save only');
await until('leaving the form again', () => location.pathname === '/my-spaces');

await visit('/my-spaces', 'my-spaces');
await until('saying that it has to start again', rowSays('once it starts again'));
press('Start again');
await until('running what changed', () => rowSays('Open now')() && !rowSays('once it starts again')());
press('Stop');
await until('stopping the room', rowSays('Stopped'));
press('Delete');
press('Delete it for good');
await until('deleting the room', () => on('spaces').textContent.includes('No rooms yet'));

await visit(link.getAttribute('href'), 'enter');
await until('saying that it is gone', () => on('enter').textContent.includes('No such room'));
nothingBroke();
process.exit(0);

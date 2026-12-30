// The bill of Shared Spaces. It follows the rooms while the page is open.

import { address, get, getPage, post, remove, segment } from './api.js';
import { fill, h, reconcile, setText } from './dom.js';
import { colour, galaxies, galaxyName, offer } from './galaxies.js';
import { maybeSession, reminders, tellMe } from './shell.js';
import { lacks, names, standing } from './standing.js';
import { exactly, machine, today, weekly, when } from './time.js';
import { button, count, disclosure, empty, field, form, input, load, newId, outcome, remembered, select } from './ui.js';
import { terminalWindow } from './window.js';

const EVERY_MS = 15_000;

const region = document.getElementById('spaces');
const playing = document.getElementById('playing');
const stale = document.getElementById('stale');
const changes = document.getElementById('changes');

let map = new Map();
let owner = null;
let list = null;
let shownAt = 0;
let last = new Map();
const rows = new Map();

const refreshWindow = terminalWindow(
  document.getElementById('terminal'),
  'spaces',
  'Or pick one from a terminal in game',
  () => ({ galaxy: playing.value || remembered.get('playing-from') }),
);

/** Every room. One that changed places between two pages counts once. */
async function ask() {
  const galaxy = playing.value;
  const all = new Map();
  let before = '';
  do {
    const { items, next } = await getPage(address('/api/v1/spaces', { galaxy, before }));
    for (const space of items) all.set(space.space_id, space);
    before = next;
  } while (before);
  return [...all.values()];
}

// ------------------------------------------------------------ One room

/** What stands under the name, and whether the player's galaxy lets them in at all. */
function words(space) {
  const { entry, status } = space;
  if (entry?.kind === 'not_approved') {
    return { line: 'Your galaxy doesn’t let its players into this room.', blocked: true };
  }
  if (entry?.kind === 'unsupported') {
    const line = [
      lacks(entry.galaxy) && `Your galaxy doesn’t support what this room needs yet: ${names(entry.galaxy)}.`,
      lacks(entry.client) && `Your game also needs the right version of ${names(entry.client)}.`,
    ];
    return { line: line.filter(Boolean).join(' '), blocked: true };
  }
  const parts = [space.blurb];
  if (space.access.kind === 'guild') parts.push('Guild members only.');
  if (entry?.kind === 'depends_on_client') {
    parts.push(`You can enter if your game has the right version of ${names(entry)}. If it does not, install it as a mod.`);
  }
  if (entry?.kind === 'spectator_only') {
    const missing = [entry.galaxy, entry.client].filter(lacks).map(names).join(', ');
    parts.push(`You can come and watch. Taking part needs ${missing}.`);
  }
  return { line: parts.filter(Boolean).join(' '), blocked: false, open: status.kind === 'open' };
}

const isFull = ({ status }) => status.kind === 'open' && status.visitors >= status.max_visitors;

function here({ status }) {
  if (status.kind !== 'open') return '';
  if (!status.visitors) return 'Nobody here yet';
  const full = status.visitors >= status.max_visitors ? '. Full right now.' : '';
  return `${count(status.visitors, 'here', 'here')}, from ${count(status.galaxies.length, 'galaxy', 'galaxies')}${full}`;
}

function build(first) {
  const id = first.space_id;
  const name = h('h3', { id: `name-${id}` });
  const time = h('p', { class: 'when' });
  const line = h('p', { class: 'line' });
  const host = h('p', { class: 'line' });
  const visitors = h('p', { class: 'here' });
  const people = h('span');
  const pennants = h('span', { class: 'here' });
  const action = h('div');
  const panel = h('div', { class: 'more', id: newId(), hidden: true });
  const said = outcome();
  const element = h(
    'li',
    { id: `space-${id}`, 'aria-labelledby': name.id },
    time,
    h('div', {}, name, line, host, visitors),
    action,
    panel,
    said.element,
  );
  let control = '';
  let from = '';
  let latest = first;

  function update(space) {
    latest = space;
    const { status } = space;
    const { line: text, blocked, open } = words(space);
    setText(name, space.name);
    setText(line, text);
    element.classList.toggle('blocked', blocked);

    if (status.kind === 'open') {
      time.classList.add('live');
      setText(time, 'Open now');
    } else {
      time.classList.remove('live');
      const at = status.starts_at_unix;
      const label = at ? when(at) : space.by_creator ? 'Closed right now' : 'No date yet';
      if (time.textContent !== label) {
        fill(time, at ? h('time', { datetime: machine(at), title: exactly(at) }, label) : label);
      }
    }

    host.hidden = !space.hosted_by || blocked;
    const { slug, name: by } = space.hosted_by ?? {};
    if (slug && (host.dataset.slug !== slug || host.dataset.name !== by)) {
      Object.assign(host.dataset, { slug, name: by });
      fill(host, 'Hosted by ', h('a', { href: `/communities/${segment(slug)}` }, by), '.');
    }

    visitors.hidden = status.kind !== 'open';
    setText(people, here(space));
    const present = status.kind === 'open' ? status.galaxies : [];
    if (from !== present.join()) {
      from = present.join();
      fill(pennants, present.map((galaxy) => colour(h('span', { class: 'gx' }, galaxyName(map, galaxy)), map, galaxy)));
    }
    if (!people.isConnected) fill(visitors, people, pennants);

    // The control stays the same element until it has to be another one, so it keeps focus.
    // A creator's room has no dates, so there is nothing to be told about.
    const wanted = blocked ? 'none' : open ? 'enter' : space.by_creator ? 'closed' : `tell ${Boolean(status.starts_at_unix)}`;
    if (wanted !== control) {
      const focused = action.contains(document.activeElement);
      control = wanted;
      panel.hidden = true;
      said.clear();
      if (blocked) fill(action, h('span', { class: 'act off' }, 'Not available'));
      else if (open) fill(action, disclosure('act go', 'Enter from your game', panel, () => howToEnter(latest)));
      else if (wanted === 'closed') fill(action);
      else {
        const calendar = status.starts_at_unix ? `/api/v1/spaces/${segment(id)}/next.ics` : null;
        fill(action, tellMe(owner, { kind: 'space', id }, space.name, calendar, panel, said));
      }
      const button = action.querySelector('button');
      if (focused) button?.focus({ preventScroll: true });
      button?.setAttribute('aria-describedby', name.id);
    }
  }
  return { element, update };
}

const howToEnter = (space) => [
  h('ol', {},
    h('li', {}, 'In your own game, go to a Shared Spaces terminal and use it.'),
    h('li', {}, `Pick “${space.name}” and choose Enter.`),
    h('li', {}, 'You arrive as the character you are playing. Leave, and you are back where you stood.'),
  ),
  h('p', { class: 'note' },
    'Not on your terminal? Your galaxy chooses what its terminals show, and leaves out what it can’t enter. Choose your galaxy under “Playing from” to see why.'),
  isFull(space) && h('p', { class: 'note' }, 'The room is full right now, so the terminal may ask you to wait.'),
];

// ------------------------------------------------------------ The list

/** Says out loud only what changes whether someone can go in. */
function announce(spaces) {
  const kinds = new Map(spaces.map((space) => [space.space_id, isFull(space) ? 'full' : space.status.kind]));
  const said = spaces.flatMap(({ space_id: id, name }) => {
    const [before, after] = [last.get(id), kinds.get(id)];
    if (!before || before === after) return [];
    if (after === 'full') return [`${name} is full.`];
    if (after === 'open') return [before === 'full' ? `${name} has room again.` : `${name} is open now.`];
    return [`${name} has closed.`];
  });
  last = kinds;
  if (said.length) setText(changes, said.join(' '));
}

function show(spaces) {
  if (!spaces.length) {
    rows.clear();
    list = null;
    fill(region, empty('No rooms yet', 'No Shared Space is on the network right now. They appear here as soon as one is.'));
    return;
  }
  if (!list) {
    list = h('ul', { class: 'bill' });
    fill(region, list);
  }
  // Rows change height and place above what someone is reading. This keeps that where it is.
  const focused = document.activeElement?.closest?.('.bill > li');
  const inView = (element) => {
    const { top, bottom } = element.getBoundingClientRect();
    return bottom > 0 && top < window.innerHeight;
  };
  const scrolled = list.getBoundingClientRect().top < 0;
  const anchor = focused && inView(focused) ? focused : scrolled && [...list.children].find(inView);
  const before = anchor && anchor.getBoundingClientRect().top;
  reconcile(list, rows, spaces, (space) => space.space_id, build);
  if (anchor?.isConnected) {
    const moved = anchor.getBoundingClientRect().top - before;
    if (Math.abs(moved) >= 1) window.scrollBy({ top: moved, behavior: 'instant' });
  }
  announce(spaces);
  hosting.offer(spaces);
}

async function refresh() {
  // Until the first answer, the panel says how that is going.
  if (!shownAt) return;
  const chosen = playing.value;
  try {
    const spaces = await ask();
    if (chosen !== playing.value) return;
    show(spaces);
    shownAt = Date.now();
    stale.hidden = true;
  } catch {
    const minutes = Math.floor((Date.now() - shownAt) / 60_000);
    const since = minutes ? `for ${count(minutes, 'minute', 'minutes')}` : 'just now';
    setText(stale, `The network directory did not answer ${since}. This is what it last said.`);
    stale.hidden = false;
  }
}

let timer;
function follow() {
  clearTimeout(timer);
  timer = setTimeout(async () => {
    if (document.visibilityState === 'visible') await Promise.all([refresh(), refreshWindow()]);
    follow();
  }, EVERY_MS);
}
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState !== 'visible' || Date.now() - shownAt < EVERY_MS) return;
  refresh();
  refreshWindow();
  follow();
});

// ------------------------------------------------------------ Hosting

const reach = ({ requires, galaxies: all }) => [
  h('h3', { class: 'sub-h' }, 'What it needs'),
  h('p', { class: 'note' }, requires ? `${names(requires)}.` : 'Nobody knows until the room has run once.'),
  h('ul', { class: 'note' }, all.map((galaxy) => h('li', {}, `${galaxyName(map, galaxy.galaxy_id)} ${standing(galaxy)}`))),
];

/** What a room needs, or nothing if that is not for everyone and this player is no host of it. */
async function askReach(id) {
  try {
    return await get(`/api/v1/spaces/${segment(id)}/galaxies`);
  } catch (error) {
    if (error.status !== 404) throw error;
    return null;
  }
}

/** Dates are added by the hosts a room's operator named, which only the Platform knows. */
const hosting = {
  element: document.getElementById('hosting'),
  control: null,
  offer(spaces) {
    if (!owner) return;
    if (!this.control) this.build();
    const names = spaces.map((space) => [space.space_id, space.name]);
    if (JSON.stringify(names) === this.names) return;
    this.names = JSON.stringify(names);
    const chosen = this.control.value;
    fill(this.control, names.map(([id, name]) => h('option', { value: id }, name)));
    if (names.some(([id]) => id === chosen)) this.control.value = chosen;
  },
  build() {
    this.control = select('space', []);
    const dates = h('div', { class: 'region' });
    const showDates = () => load(dates, () => get(`/api/v1/spaces/${segment(this.control.value)}`), (space) => {
      const said = outcome();
      const upcoming = space.dates.map((date) => {
        const row = h('div', { class: 'tool-row' }, h('p', {}, exactly(date.starts_at_unix)));
        row.append(button('act', 'Cancel it', said, async () => {
          await remove(`/api/v1/spaces/${segment(space.space_id)}/events/${segment(date.event_id)}`);
          row.remove();
          said.good('Cancelled.');
          refresh();
        }));
        return row;
      });
      fill(dates, h('h3', { class: 'sub-h' }, 'Coming up'), upcoming.length ? upcoming : h('p', { class: 'note' }, 'No dates yet.'), said.element);
    });
    const needs = h('div', { class: 'region' });
    const showNeeds = () => load(needs, () => askReach(this.control.value), (space) =>
      fill(needs, space ? reach(space) : h('p', { class: 'note' }, 'Only its hosts and its guild see what this room needs. If you are in its guild, link your character again: what your galaxy says about your guild counts for an hour.')));
    const showRoom = () => Promise.all([showDates(), showNeeds()]);
    this.control.addEventListener('change', showRoom);
    const add = form(
      [
        field('Room', this.control, 'You can add dates to rooms whose operator named you as a host.'),
        h('div', { class: 'fields' },
          field('First date', input('date', { type: 'date', required: true, min: today(), value: today() })),
          field('Starts', input('time', { type: 'time', required: true, value: '19:00' })),
          field('Lasts', select('hours', [['1', '1 hour'], ['2', '2 hours'], ['3', '3 hours'], ['4', '4 hours'], ['6', '6 hours']], '3')),
          field('Repeats', select('weeks', [['1', 'Just once'], ['2', '2 weeks'], ['4', '4 weeks'], ['8', '8 weeks'], ['12', '12 weeks']], '1')),
        ),
        h('p', { class: 'note' }, 'Times are in your own time zone. A weekly date keeps its hour when your clocks change.'),
      ],
      'Add to the bill',
      async (values, said) => {
        const starts = weekly(values.date, values.time, Number(values.weeks));
        for (const [at, start] of starts.entries()) {
          try {
            await post(`/api/v1/spaces/${segment(values.space)}/events`, {
              starts_at_unix: start,
              ends_at_unix: start + Number(values.hours) * 3600,
            });
          } catch (error) {
            if (at) error.message = `${count(at, 'date was', 'dates were')} added, then: ${error.message}`;
            await Promise.all([showDates(), refresh()]);
            throw error;
          }
        }
        said.good(`Added. ${count(starts.length, 'date is', 'dates are')} on the bill.`);
        await Promise.all([showDates(), refresh()]);
      },
    );
    const tool = h('details', { class: 'tool' }, h('summary', {}, 'Host a night'), h('div', { class: 'stack' }, add, dates, needs));
    tool.addEventListener('toggle', () => tool.open && !dates.childElementCount && showRoom());
    fill(this.element, tool);
  },
};

// ------------------------------------------------------------ Start

playing.addEventListener('change', () => {
  remembered.set('playing-from', playing.value);
  refresh();
  refreshWindow();
});

load(
  region,
  async () => {
    [map, owner] = await Promise.all([galaxies(), maybeSession()]);
    if (playing.options.length === 1) {
      offer(playing, map, remembered.get('playing-from'));
      // A galaxy that has left the network is not remembered.
      remembered.set('playing-from', playing.value);
    }
    if (owner) await reminders.load();
    return ask();
  },
  (spaces) => {
    show(spaces);
    shownAt = Date.now();
    const named = ({ id }) => new URL(`#${id}`, location.href).hash === location.hash;
    if (location.hash) [...(list?.children ?? [])].find(named)?.scrollIntoView();
  },
  'Reading the bill',
).then(follow);

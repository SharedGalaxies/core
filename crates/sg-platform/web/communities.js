// The directory: tabs for interests, a list, and a form to be on it.

import { address, get, getPage, post, segment } from './api.js';
import { fill, h } from './dom.js';
import { galaxies, offer, pennant } from './galaxies.js';
import { byline, calendarOf, invitation, KINDS, pageOf, roster, where } from './listing.js';
import { maybeSession, reminders, signInLink, tellMe } from './shell.js';
import { fullLabel, galaxyTag, interestChip } from './tags.js';
import { today, weekly } from './time.js';
import { checks, disclosure, empty, field, form, input, load, newId, once, outcome, select } from './ui.js';
import { terminalWindow } from './window.js';

const PAGE = 20;

const region = document.getElementById('listings');
const tabs = document.getElementById('tabs');
const picked = document.getElementById('picked');
const more = document.getElementById('more');
const filters = document.getElementById('filters');

const search = new URLSearchParams(location.search);
let tag = search.get('tag') ?? '';
let map = new Map();
let tags = [];
/** A galaxy's own tag that a link brought here. It has a tab while it is wanted. */
let guest = null;
let owner = null;

const refreshWindow = terminalWindow(
  document.getElementById('terminal'),
  'communities',
  'The same directory, in game',
  () => ({ tag }),
);

// ---------------------------------------------------------------- Rows

function row(listing) {
  const panel = h('div', { class: 'more', id: newId(), hidden: true });
  const said = outcome();
  const name = h('h3', { id: newId() }, h('a', { href: pageOf(listing) }, listing.name));
  const action = act(listing, panel, said);
  action.querySelector('a, button')?.setAttribute('aria-describedby', name.id);
  return h(
    'li',
    {},
    h('span', { class: 'kind' }, KINDS[listing.detail.kind]),
    h('div', { class: 'main' }, name, h('p', {}, byline(listing, map))),
    h('div', { class: 'where' }, where(listing, map)),
    action,
    panel,
    said.element,
  );
}

function personRow({ person, characters, interests }) {
  const page = `/passport/${segment(person.handle)}`;
  const name = h('h3', { id: newId() }, h('a', { href: page }, person.name));
  const marks = [...new Set(characters.map((one) => one.galaxy_id))].map((id) => pennant(map, id));
  return h(
    'li',
    {},
    h('span', { class: 'kind' }, 'Player'),
    h('div', { class: 'main' }, name, h('p', {}, `Plays ${characters.map((one) => one.name).join(', ')}.`)),
    h('div', { class: 'where' }, marks),
    h('p', { class: 'do' }, h('a', { href: page, 'aria-describedby': name.id }, 'See Passport')),
    interests.length > 0 && h('ul', { class: 'into', 'aria-label': 'Interests' }, interests.map((one) =>
      h('li', {}, interestChip(one, map)))),
  );
}

function act(listing, panel, said) {
  switch (listing.detail.kind) {
    case 'guild':
      return h('p', { class: 'do plain' }, roster(listing));
    case 'discord':
      return h('p', { class: 'do' }, invitation(listing));
    case 'playgroup': {
      const target = { kind: 'community', id: listing.slug };
      return h('div', { class: 'do' }, tellMe(owner, target, listing.name, calendarOf(listing), panel, said));
    }
    default:
      return h('div', { class: 'do' }, disclosure('act', 'Reply', panel, () => replyForm(listing)));
  }
}

function replyForm(listing) {
  if (!owner) return h('p', {}, signInLink('Sign in'), ` to answer ${listing.posted_by.name}.`);
  return form(
    [field(`To ${listing.posted_by.name}`, input('message', { required: true, maxlength: '500' }),
      `They see your handle, ${owner.as_others_see_it.handle}, and this one note. Say how to reach you.`)],
    'Send',
    async ({ message }, said, element) => {
      await post(`/api/v1/communities/${segment(listing.slug)}/replies`, { message });
      element.reset();
      said.good('Sent to their inbox.');
    },
  );
}

// ---------------------------------------------------------------- List

const query = () => {
  const { q, kind, galaxy } = Object.fromEntries(new FormData(filters));
  return { q: q.trim(), kind, galaxy, tag, limit: PAGE };
};
/** People are a list of their own, and the same filters narrow it. */
const lists = (kind) => (kind === 'people'
  ? { path: '/api/v1/people', kind: '', draw: personRow }
  : { path: '/api/v1/communities', kind, draw: row });
/** Counts the lists that were asked for. What belongs to an earlier one has no say in the page. */
let generation = 0;
const ask = (wanted) => {
  const { path, kind } = lists(wanted.kind);
  return getPage(address(path, { ...wanted, kind }));
};

/** Asks for the first page of what the filters say now, and keeps that with the answer. */
async function first() {
  const wanted = query();
  return { wanted, ...(await ask(wanted)) };
}

function show({ wanted, items, next }) {
  const shown = generation;
  more.replaceChildren();
  const { q, kind, galaxy, tag } = wanted;
  const { draw } = lists(kind);
  if (!items.length) {
    const narrow = q || kind || galaxy || tag;
    fill(region, kind === 'people'
      ? empty('Nobody found', 'Only players who chose to be found are listed here. You can be one of them.',
          h('a', { class: 'act', href: '/passport' }, 'Your Passport'))
      : narrow
      ? empty('Nothing found', 'No listing matches this. Try another tab or fewer filters.')
      : empty('Nothing listed yet', 'The first guild, Discord or playgroup to be listed appears here.'));
    return;
  }
  const list = h('ul', { class: 'listings' }, items.map(draw));
  fill(region, list);
  if (!next) return;
  const said = outcome();
  const button = h('button', { class: 'sbtn go', type: 'button' }, 'More');
  let cursor = next;
  button.addEventListener('click', () =>
    once(button, said, async () => {
      let page;
      try {
        page = await ask({ ...wanted, before: cursor });
      } catch (error) {
        if (shown !== generation) return;
        throw error;
      }
      // The list this page continues may be gone by now.
      if (shown !== generation) return;
      const added = page.items.map(draw);
      list.append(...added);
      added[0]?.querySelector('a')?.focus();
      cursor = page.next;
      if (!cursor) more.replaceChildren();
    }),
  );
  fill(more, said.element, button);
}

/** Reloading the page or sharing its address brings the same list. */
function keepAddress() {
  const { q, kind, galaxy } = query();
  history.replaceState(null, '', address('/communities', { q, kind, galaxy, tag }));
}

/** Set once the page has what every row and tab needs. */
let ready = false;

function reload() {
  // The page is still opening, and reads the filters itself when it is.
  if (!ready) return;
  generation += 1;
  // This button continues the list that goes away.
  more.replaceChildren();
  keepAddress();
  return load(region, first, show);
}

// ---------------------------------------------------------------- Tabs

function drawTabs() {
  const all = [{ id: '', label: 'All' }, ...tags];
  if (!all.some(({ id }) => id === tag)) {
    guest = galaxyTag(tag, map);
    if (!guest) tag = '';
  }
  if (guest) all.push({ id: guest.id, label: fullLabel(guest, map) });
  fill(tabs, all.map(({ id, label }) =>
    h('button', {
      type: 'button',
      role: 'tab',
      id: `tab-${id || 'all'}`,
      'aria-controls': 'listings',
      'aria-selected': String(id === tag),
      tabindex: id === tag ? '0' : '-1',
      'data-tag': id,
    }, label),
  ));
  region.setAttribute('aria-labelledby', `tab-${tag || 'all'}`);
  drawPicked();
}

/** Says that a galaxy's own tag narrows the list, with a way out of it. */
function drawPicked() {
  const active = guest && guest.id === tag;
  fill(picked, active && [
    h('span', {}, `Only ${fullLabel(guest, map)}`),
    h('button', { class: 'text-btn', type: 'button', on: { click: clearPicked } }, 'Clear'),
  ]);
}

function clearPicked() {
  tag = '';
  guest = null;
  drawTabs();
  tabs.children[0].focus();
  reload();
  refreshWindow();
}

function choose(tab) {
  if (tab.dataset.tag === tag) return;
  tag = tab.dataset.tag;
  for (const other of tabs.children) {
    other.setAttribute('aria-selected', String(other === tab));
    other.tabIndex = other === tab ? 0 : -1;
  }
  region.setAttribute('aria-labelledby', tab.id);
  drawPicked();
  reload();
  refreshWindow();
}

tabs.addEventListener('click', (event) => {
  const tab = event.target.closest('[role="tab"]');
  if (tab) choose(tab);
});
tabs.addEventListener('keydown', (event) => {
  const all = [...tabs.children];
  const at = all.indexOf(document.activeElement);
  const to = { ArrowRight: at + 1, ArrowLeft: at - 1, Home: 0, End: all.length - 1 }[event.key];
  if (at < 0 || to === undefined) return;
  event.preventDefault();
  const tab = all[(to + all.length) % all.length];
  tab.focus();
  choose(tab);
});

let typing;
filters.addEventListener('input', (event) => {
  clearTimeout(typing);
  typing = setTimeout(reload, event.target.name === 'q' ? 300 : 0);
});
filters.addEventListener('submit', (event) => {
  event.preventDefault();
  clearTimeout(typing);
  reload();
});

// ------------------------------------------------------------- Posting

function postTool() {
  const place = document.getElementById('post');
  if (!owner) {
    fill(place, h('p', { class: 'note' }, signInLink('Sign in'), ' to list a community or post a notice.'));
    return;
  }
  const kind = select('kind', [
    ['guild', 'A guild'],
    ['discord', 'A Discord'],
    ['playgroup', 'A playgroup'],
    ['looking_for', 'A notice: looking for someone'],
  ]);
  const interests = checks('Interests, up to five', 'tags', tags.map(({ id, label }) => [id, label]));
  const on = checks('Galaxies', 'galaxies', [...map.values()].map((galaxy) => [galaxy.galaxy_id, galaxy.name]));
  const invite = field('Invite link', input('invite_url', { type: 'url', placeholder: 'https://discord.gg/…', required: true }));
  const members = field('Members', input('members', { type: 'number', min: '0', inputmode: 'numeric' }), 'As you count them. Leave it empty if you would rather not say.');
  const cadence = field('How often', input('cadence', { maxlength: '80', placeholder: 'Tuesdays' }));
  const dates = h('div', { class: 'fields' },
    field('Next session', input('date', { type: 'date', min: today() })),
    field('Starts', input('time', { type: 'time', value: '19:00' })),
    field('Repeats', select('weeks', [['1', 'Just once'], ['4', '4 weeks'], ['8', '8 weeks'], ['12', '12 weeks']], '12')));
  const chapters = h('p', { class: 'note' }, 'You add the guild’s chapters on its page once it is listed. Each galaxy confirms its own.');
  const expires = h('p', { class: 'note' }, 'A notice comes down after 30 days. Without a galaxy ticked, it is for all of them.');
  const shown = {
    guild: [chapters],
    discord: [invite, members, on.element],
    playgroup: [on.element, cadence, dates],
    looking_for: [on.element, expires],
  };
  const parts = [chapters, invite, members, on.element, cadence, dates, expires];
  // A field of another kind is neither shown nor required.
  const adapt = () => {
    for (const part of parts) {
      const wanted = shown[kind.value].includes(part);
      part.hidden = !wanted;
      for (const control of part.querySelectorAll('input, select')) control.disabled = !wanted;
    }
  };
  kind.addEventListener('change', adapt);
  adapt();
  const send = async (values) => {
    const listing = { kind: values.kind, name: values.name, blurb: values.blurb, tags: interests.values() };
    if (values.kind === 'discord') {
      listing.invite_url = values.invite_url;
      listing.members = values.members ? Number(values.members) : null;
    }
    if (values.kind !== 'guild') listing.galaxies = on.values();
    if (values.kind === 'playgroup') {
      listing.cadence = values.cadence;
      listing.next_sessions = values.date && values.time ? weekly(values.date, values.time, Number(values.weeks)) : [];
    }
    const created = await post('/api/v1/communities', listing);
    location.assign(pageOf(created));
  };
  const element = form([
    field('What is it?', kind),
    field('Name', input('name', { required: true, maxlength: '80' })),
    field('In a line or two', input('blurb', { maxlength: '280' })),
    interests.element,
    ...parts,
  ], 'Put it in the directory', send);
  fill(place, h('details', { class: 'tool' }, h('summary', {}, 'List yours'), element));
}

for (const name of ['q', 'kind']) filters.elements[name].value = search.get(name) ?? '';

async function setUp() {
  [map, tags, owner] = await Promise.all([galaxies(), get('/api/v1/tags'), maybeSession()]);
  if (filters.elements.galaxy.options.length === 1) offer(filters.elements.galaxy, map, search.get('galaxy') ?? '');
  if (owner) await reminders.load();
  drawTabs();
  postTool();
  ready = true;
}

load(
  region,
  async () => {
    if (!ready) await setUp();
    keepAddress();
    return first();
  },
  show,
  'Opening the directory',
);

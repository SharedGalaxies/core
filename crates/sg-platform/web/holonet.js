// The news of every galaxy: one's own feed when signed in, all of it otherwise.

import { address, get, getPage, segment } from './api.js';
import { fill, h, outside } from './dom.js';
import { colour, galaxies, galaxyName, offer, pennant } from './galaxies.js';
import { follows, maybeSession, reminders, signInLink, tellMe, toggle } from './shell.js';
import { ago, exactly, machine } from './time.js';
import { disclosure, empty, load, newId, once, outcome, select } from './ui.js';
import { terminalWindow } from './window.js';

const PAGE = 20;
const SECTIONS = {
  shared_space: 'Shared Space',
  galaxy_news: 'Galaxy news',
  guild: 'Guild',
  player_city: 'Player city',
};

const region = document.getElementById('feed');
const following = document.getElementById('following');
const choose = document.getElementById('choose');
const title = document.getElementById('feed-title');

const filter = Object.fromEntries(
  ['tag', 'galaxy', 'community'].map((name) => [name, new URLSearchParams(location.search).get(name) ?? '']),
);
const filtered = () => Object.values(filter).some(Boolean);
let everything = filtered();
let map = new Map();
let tags = [];
let owner = null;

terminalWindow(document.getElementById('terminal'), 'holonet', 'The same feed, in game');

// ------------------------------------------------------------- Stories

const source = (story) => [
  story.galaxy_id
    ? pennant(map, story.galaxy_id)
    : h('span', { class: 'gx' }, 'The network'),
  h('em', {}, SECTIONS[story.section] ?? 'News'),
];

/** Where a story leads: its room, its community, and the address its galaxy gave. */
function foot(story) {
  const links = [
    story.space_id && h('a', { href: `/spaces#space-${segment(story.space_id)}` }, 'See the room'),
    story.community &&
      h('a', { href: `/communities/${segment(story.community.slug)}` }, story.community.name),
    story.link && outside(story.link, 'Read more', h('span', { class: 'sr' }, `: ${story.headline}`)),
  ].filter(Boolean);
  return links.length ? h('p', { class: 'foot' }, links) : null;
}

function leadStory(story) {
  const said = outcome();
  const panel = h('div', { class: 'more', id: newId(), hidden: true });
  const open = story.story_id.endsWith(':open');
  let action = null;
  if (story.space_id && open) {
    action = h('a', { class: 'act go', href: `/spaces#space-${segment(story.space_id)}` }, 'Enter from your game');
  } else if (story.space_id) {
    const target = { kind: 'space', id: story.space_id };
    const calendar = `/api/v1/spaces/${segment(story.space_id)}/next.ics`;
    action = tellMe(owner, target, story.headline, calendar, panel, said);
  }
  const element = h(
    'article',
    { class: 'lead' },
    h('div', {},
      h('p', { class: 'src' }, source(story)),
      h('h3', {}, story.headline),
      h('p', { class: 'sum' }, story.summary),
      foot(open ? { ...story, space_id: null } : story),
    ),
    action,
    panel,
    said.element,
  );
  return colour(element, map, story.galaxy_id);
}

const row = (story) =>
  colour(
    h('li', {},
      h('p', { class: 'src' }, source(story)),
      h('h3', {}, story.headline),
      h('time', { datetime: machine(story.published_at_unix), title: exactly(story.published_at_unix) },
        ago(story.published_at_unix)),
      story.summary && h('p', { class: 'sum' }, story.summary),
      foot(story),
    ),
    map,
    story.galaxy_id,
  );

// ---------------------------------------------------------------- Feed

/** A page as `{ lead, stories, next }`, whichever feed it is from. */
async function ask(before) {
  if (owner && !everything) {
    const { items, next } = await getPage(address('/api/v1/me/holonet', { limit: PAGE, before }));
    return { lead: before ? null : items.lead, stories: items.stories, next };
  }
  const { items, next } = await getPage(address('/api/v1/holonet', { ...filter, limit: PAGE, before }));
  if (before || !items.length) return { lead: null, stories: items, next };
  // The personal feed comes with its lead. Here a room that is open or about to be goes first.
  const lead = items.find((story) => story.section === 'shared_space') ?? items[0];
  return { lead, stories: items.filter((story) => story !== lead), next };
}

function show({ lead, stories, next }) {
  if (!lead && !stories.length) {
    const words = filtered() && everything
      ? ['Nothing here', 'No story matches this. Try another tag or galaxy.']
      : ['No news yet', 'Galaxies, guilds and open rooms make the news. Nothing has happened so far.'];
    fill(region, empty(...words));
    return;
  }
  const list = h('ul', { class: 'feed' }, stories.map(row));
  const said = outcome();
  const older = h('button', { class: 'act', type: 'button' }, 'Older news');
  const more = h('div', { class: 'older' }, older, said.element);
  let cursor = next;
  older.addEventListener('click', () =>
    once(older, said, async () => {
      const page = await ask(cursor);
      const added = page.stories.map(row);
      list.append(...added);
      cursor = page.next;
      if (added.length) {
        added[0].tabIndex = -1;
        added[0].focus({ preventScroll: true });
      }
      more.hidden = !cursor;
    }),
  );
  more.hidden = !cursor;
  fill(region, lead && leadStory(lead), list, more);
}

const reload = () => load(region, () => ask(), show, 'Receiving');

// ----------------------------------------------------------- Following

const label = ({ kind, id }) => {
  if (kind === 'galaxy') return pennant(map, id);
  if (kind === 'tag') return tags.find((tag) => tag.id === id)?.label ?? id;
  return id.replaceAll('-', ' ');
};

async function showFollowing() {
  title.textContent = owner && !everything ? 'Your feed' : 'Every galaxy';
  if (!owner) {
    fill(following, h('span', {}, signInLink('Sign in'), ' to choose what you follow'));
    return;
  }
  const list = everything ? [] : await get('/api/v1/me/follows');
  const panel = h('div', { class: 'choose' });
  fill(choose, panel);
  fill(
    following,
    everything
      ? null
      : list.length
        ? ['Following ', list.map((target) => h('span', { class: 'chip' }, label(target)))]
        : 'Following nothing yet, so this is all of it',
    disclosure('chip', 'Choose', panel, choices),
    h('button', { class: 'chip', type: 'button', on: { click: switchFeed } }, everything ? 'Back to your feed' : 'See everything'),
  );
}

function switchFeed() {
  everything = !everything;
  showFilters();
  Promise.all([showFollowing(), reload()]).then(() => following.querySelector('button:last-child')?.focus());
}

/** Everything that can be followed from here. Communities and rooms have their own button. */
function choices() {
  const said = outcome();
  const chip = (target, name) => {
    const words = () => name;
    const after = () => {
      if (!everything) reload();
    };
    const control = toggle(follows, target, target.kind === 'galaxy' ? 'chip gx' : 'chip', words, said, after);
    return target.kind === 'galaxy' ? colour(control, map, target.id) : control;
  };
  const group = (name, chips) =>
    h('div', { class: 'stack', role: 'group', 'aria-label': name }, h('p', { class: 'label' }, name), h('div', { class: 'actions' }, chips));
  return [
    group('Follow interests', tags.map((tag) => chip({ kind: 'tag', id: tag.id }, tag.label))),
    group('Follow galaxies', [...map.values()].map((galaxy) => chip({ kind: 'galaxy', id: galaxy.galaxy_id }, galaxy.name))),
    h('p', { class: 'note' }, 'You can follow a guild or another community on its own page.'),
    said.element,
  ];
}

/** Narrows the public feed. The address keeps the choice, so that it can be shared. */
function showFilters() {
  const old = document.getElementById('narrow');
  old?.remove();
  if (owner && !everything) return;
  const tag = select('tag', [['', 'All interests'], ...tags.map(({ id, label: words }) => [id, words])], filter.tag);
  const galaxy = select('galaxy', [['', 'All galaxies']]);
  offer(galaxy, map, filter.galaxy);
  if (tag.selectedIndex < 0) tag.value = '';
  const narrow = () => {
    Object.assign(filter, { tag: tag.value, galaxy: galaxy.value });
    history.replaceState(null, '', address('/holonet', filter));
    reload();
  };
  tag.addEventListener('change', narrow);
  galaxy.addEventListener('change', narrow);
  choose.after(
    h('div', { id: 'narrow', class: 'choose filters' },
      h('label', {}, 'Interest', tag),
      h('label', {}, 'Galaxy', galaxy),
    ),
  );
}

load(
  region,
  async () => {
    [map, tags, owner] = await Promise.all([galaxies(), get('/api/v1/tags'), maybeSession()]);
    if (owner) await Promise.all([follows.load(), reminders.load()]);
    return ask();
  },
  async (page) => {
    await showFollowing();
    showFilters();
    show(page);
  },
  'Receiving',
);

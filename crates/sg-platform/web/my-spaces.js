// The Shared Spaces that a creator made: how they are doing, and what can be done with them.

import { get, post, remove, segment } from './api.js';
import { fill, h, reconcile, setText } from './dom.js';
import { session, signInLink } from './shell.js';
import { exactly, machine, when } from './time.js';
import { button, count, disclosure, empty, load, newId, outcome, twice } from './ui.js';

const EVERY_MS = 15_000;
/** While a room starts, which takes a few seconds. */
const SOON_MS = 1500;

const region = document.getElementById('spaces');
const used = document.getElementById('used');
const stale = document.getElementById('stale');
const changes = document.getElementById('changes');

const rows = new Map();
/** Stands under the rooms. */
const foot = h('div', { class: 'bill-foot' });
let list = null;
let last = new Map();
let timer;

const LABELS = {
  draft: 'Draft',
  starting: 'Starting',
  running: 'Open now',
  idle_sleeping: 'Asleep',
  stopped: 'Stopped',
  taken_down: 'Taken down',
};
const isOpen = ({ state }) => ['starting', 'running', 'idle_sleeping'].includes(state);

function words(space) {
  const { state, problem } = space;
  if (state === 'taken_down') {
    return `Shared Galaxies took this room down: ${space.takedown_reason} It can’t be changed or started until they give it back.`;
  }
  if (problem) return `It stopped by itself: ${problem}`;
  if (space.needs_restart) return 'You changed what it is made of. Visitors see that once it starts again.';
  if (state === 'idle_sleeping') return 'Nobody is there. It wakes when someone enters, which takes a few seconds.';
  if (state === 'draft') return space.invited ? 'Only you see it until you start it.' : 'Only you see it.';
  if (state === 'starting') return 'This takes a few seconds.';
  if (state === 'running') return space.visitors ? count(space.visitors, 'visitor', 'visitors') : 'Nobody here yet.';
  return '';
}

function wayIn({ access, listed }) {
  if (access.kind === 'link') return 'Only its link leads there.';
  const who = access.kind === 'community' ? 'For members of your guild' : 'For everyone';
  return `${who}${listed ? '' : ', and not on the website'}.`;
}

const DONE = {
  created: 'Made',
  changed: 'Changed',
  started: 'Started',
  stopped: 'Stopped',
  failed: 'Failed',
  taken_down: 'Taken down',
  restored: 'Given back',
};
const BY = { creator: 'you', operator: 'Shared Galaxies', node: 'itself' };

const details = (space) => [
  h('h4', { class: 'sub-h' }, 'Invite people'),
  h('p', {}, 'Send this link. It says how to enter, and whoever opens it still needs a galaxy that can join.'),
  h('p', { class: 'copied' }, h('a', { href: new URL(space.link).pathname + new URL(space.link).search }, space.link)),
  h('h4', { class: 'sub-h' }, 'What happened'),
  h('ul', { class: 'note' }, space.log.slice(0, 12).map((entry) =>
    h('li', {},
      h('time', { datetime: machine(entry.at_unix), title: exactly(entry.at_unix) }, when(entry.at_unix)),
      `: ${DONE[entry.what] ?? entry.what} by ${BY[entry.by] ?? entry.by}. ${entry.note ?? ''}`.trimEnd(),
    ))),
];

function build(first) {
  const id = first.space_id;
  const path = `/api/v1/me/spaces/${segment(id)}`;
  const name = h('h3', { id: `name-${id}` });
  const state = h('p', { class: 'when' });
  const line = h('p', { class: 'line' });
  const access = h('p', { class: 'here' });
  const actions = h('div', { class: 'actions row-actions' });
  const panel = h('div', { class: 'more', id: newId(), hidden: true });
  const said = outcome();
  const element = h(
    'li',
    { id: `space-${id}`, 'aria-labelledby': name.id },
    state,
    h('div', {}, name, line, access),
    actions,
    panel,
    said.element,
  );
  let latest = first;
  let offered = '';

  const run = (what, words) => async () => {
    latest = await post(`${path}/${what}`, {});
    if (words) said.good(words);
    await refresh();
  };

  function offer(space) {
    const open = isOpen(space);
    const down = space.state === 'taken_down';
    // Without an invitation, a room can only be stopped and deleted.
    const runs = space.invited && !down;
    const wanted = `${open} ${down} ${runs}`;
    if (wanted === offered) return;
    offered = wanted;
    const focused = actions.contains(document.activeElement);
    panel.hidden = true;
    fill(actions,
      runs && !open && button('act go', 'Start', said, run('start')),
      runs && open && button('act', 'Start again', said, run('start', 'It starts again. Whoever was there is back in their own game.')),
      !down && open && button('act', 'Stop', said, run('stop')),
      runs && h('a', { class: 'act', href: `/create-space?space=${segment(id)}` }, 'Change'),
      disclosure('act', 'Link and history', panel, () => details(latest)),
      !down && twice('Delete', 'Delete it for good', said, async () => {
        await remove(path);
        await refresh();
        region.focus();
      }),
    );
    for (const control of actions.children) control.setAttribute('aria-describedby', name.id);
    if (focused) actions.querySelector('button')?.focus({ preventScroll: true });
  }

  function update(space) {
    latest = space;
    setText(name, space.name);
    setText(state, LABELS[space.state] ?? space.state);
    state.classList.toggle('live', space.state === 'running');
    setText(line, words(space));
    setText(access, wayIn(space));
    offer(space);
  }
  return { element, update };
}

/** Says out loud what became of a room that was started or stopped. */
function announce(spaces) {
  const states = new Map(spaces.map(({ space_id: id, state }) => [id, state]));
  const said = spaces.flatMap((space) => {
    const before = last.get(space.space_id);
    if (!before || before === space.state) return [];
    return [`${space.name}: ${LABELS[space.state]}. ${words(space)}`];
  });
  last = states;
  if (said.length) setText(changes, said.join(' '));
}

const make = () => h('a', { class: 'act go', href: '/create-space' }, 'Make a room');

function show({ invited, limit, spaces }) {
  const more = invited && spaces.length < limit;
  setText(used, spaces.length ? `${spaces.length} of ${limit}` : '');
  if (!spaces.length) {
    rows.clear();
    list = null;
    fill(region, invited
      ? empty('No rooms yet', 'Make one from the places and modules that Shared Galaxies hosts. It is open within seconds.', make())
      : empty('By invitation', 'Only invited creators can make rooms for now.', h('a', { class: 'act', href: '/spaces' }, 'See what’s on')));
    return;
  }
  if (!list) {
    list = h('ul', { class: 'bill' });
    fill(region, list, foot);
  }
  reconcile(list, rows, spaces.map((space) => ({ ...space, invited })), (space) => space.space_id, build);
  const ending = more ? 'more' : invited ? 'full' : 'ended';
  if (foot.dataset.shows !== ending) {
    foot.dataset.shows = ending;
    fill(foot, more ? make() : h('p', { class: 'note' }, invited
      ? `You have ${limit} rooms, which is the most you can have.`
      : 'Your invitation to make rooms has ended. You can still delete what you made.'));
  }
  announce(spaces);
}

async function refresh() {
  try {
    const mine = await get('/api/v1/me/spaces');
    show(mine);
    stale.hidden = true;
    follow(mine);
  } catch {
    setText(stale, 'The network directory did not answer. This is what it last said.');
    stale.hidden = false;
    follow({ spaces: [] });
  }
}

function follow({ spaces }) {
  clearTimeout(timer);
  const starting = spaces.some(({ state }) => state === 'starting');
  timer = setTimeout(refresh, starting ? SOON_MS : EVERY_MS);
}

load(
  region,
  async () => ((await session()) ? get('/api/v1/me/spaces') : null),
  (mine) => {
    if (!mine) {
      fill(region, empty('Sign in first', 'Your rooms belong to your Passport.', signInLink('Sign in')));
      return;
    }
    show(mine);
    follow(mine);
  },
  'Looking for your rooms',
);

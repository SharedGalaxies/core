// Where a link into a Shared Space leads: what it is, and how to get there from one's own game.

import { address, get, segment } from './api.js';
import { fill, h } from './dom.js';
import { galaxies, offer } from './galaxies.js';
import { lacks, names } from './standing.js';
import { button, count, empty, field, input, load, outcome, remembered } from './ui.js';

const region = document.getElementById('enter');
const id = new URLSearchParams(location.search).get('space') ?? '';
const path = `/api/v1/spaces/${segment(id)}`;

const STATUS = { open: 'Open now', scheduled: 'Not open yet', offline: 'Closed right now' };

function verdict({ entry, access }) {
  switch (entry?.kind) {
    case 'can_enter':
      return 'Your galaxy can join.';
    case 'depends_on_client':
      return `You can enter if your game has the right version of ${names(entry)}.`;
    case 'not_approved':
      return 'Your galaxy doesn’t let its players into this room.';
    case 'unsupported':
      return [
        lacks(entry.galaxy) && `Your galaxy doesn’t support what this room needs yet: ${names(entry.galaxy)}.`,
        lacks(entry.client) && `Your game also needs the right version of ${names(entry.client)}.`,
      ].filter(Boolean).join(' ');
    default:
      return access.kind === 'guild' ? 'For members of the guild that holds it.' : 'Your galaxy decides whether its players may enter.';
  }
}

function show({ space, links, map }) {
  const { status } = space;
  const said = outcome();
  const uri = input('link', { readonly: true, value: links.launch_uri });
  uri.addEventListener('focus', () => uri.select());
  const playing = h('select', { name: 'galaxy' }, h('option', { value: '' }, 'Pick your galaxy'));
  offer(playing, map, remembered.get('playing-from'), ({ open }) => open);
  const can = h('p', { role: 'status' });
  let asked = 0;
  /** Only the answer about the galaxy that was picked last is shown. */
  const look = async () => {
    const mine = (asked += 1);
    remembered.set('playing-from', playing.value);
    try {
      const seen = playing.value ? await get(address(path, { galaxy: playing.value })) : space;
      if (mine === asked) fill(can, verdict(seen));
    } catch (error) {
      if (mine !== asked) return;
      fill(can);
      said.bad(error);
    }
  };
  playing.addEventListener('change', look);

  fill(region, h('div', { class: 'community' },
    h('div', { class: 'tool sheet' },
      h('p', { class: 'kicker' }, STATUS[status.kind] ?? ''),
      h('h1', {}, space.name),
      space.blurb && h('p', {}, space.blurb),
      status.kind === 'open' && h('p', { class: 'note' }, status.visitors ? count(status.visitors, 'visitor', 'visitors') : 'Nobody here yet.'),
      field('Playing from', playing),
      can,
    ),
    h('div', { class: 'tool' },
      h('h2', {}, 'How to enter'),
      h('div', { class: 'more' }, h('ol', {},
        h('li', {}, 'In your own game, use a Shared Spaces terminal and pick this room, if your galaxy shows it there.'),
        h('li', {}, 'Or copy the entry link below and open it at character select, or in your galaxy’s launcher, if your galaxy offers that.'),
        h('li', {}, 'You arrive as your own character. Leave, and you are back where you stood.'),
      )),
      field('Entry link for your game', uri),
      h('div', { class: 'actions' }, button('act go', 'Copy the entry link', said, async () => {
        try {
          await navigator.clipboard.writeText(links.launch_uri);
          said.good('Copied.');
        } catch {
          uri.focus();
          said.good('Your browser doesn’t let this page copy. The link is selected, so copy it yourself.');
        }
      })),
      said.element,
      h('p', { class: 'note' }, 'The link lets nobody in by itself. Your galaxy still signs you in.'),
    ),
  ));
  look();
}

load(region, async () => {
  if (!id) return null;
  try {
    const [space, links, map] = await Promise.all([get(path), get(`${path}/entry-link`), galaxies()]);
    return { space, links, map };
  } catch (error) {
    if (error.status !== 404) throw error;
    return null;
  }
}, (answer) => {
  if (answer) show(answer);
  else fill(region, empty('No such room', 'This link leads nowhere any more. Its creator may have closed the room for good.',
    h('a', { class: 'act', href: '/spaces' }, 'See what’s on')));
}, 'Looking for the room');

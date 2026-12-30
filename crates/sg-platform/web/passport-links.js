// The owner's galaxies: linking characters in the game or on a galaxy's website, and unlinking.

import { get, post, remove, segment } from './api.js';
import { fill, h } from './dom.js';
import { galaxyName, pennant } from './galaxies.js';
import { leaveFor } from './sign-in-methods.js';
import { exactly, now } from './time.js';
import { button, outcome, remembered, twice } from './ui.js';

const LINKING = 'linking';
const LOOK_EVERY_MS = 3000;

const EVENTS = {
  linked: 'was linked',
  unlinked: 'was unlinked',
  restored: 'was linked again',
  taken_over: 'went to another Passport',
};

/** `page` has `owner()`, `renew()` and `said`. Returns the tool and a function that redraws it. */
export function linksTool(map, page) {
  const list = h('div', { class: 'stack' });
  const codePlace = h('div', { 'aria-live': 'polite' });
  const result = outcome();
  let watching = 0;
  let making = Promise.resolve();

  // ------------------------------------------------------------- In the game

  /** Gets one code after the other, since each takes the place of the one before. */
  function showCode(galaxy) {
    making = making.catch(() => {}).then(() => getCode(galaxy));
    return making;
  }

  async function getCode(galaxy) {
    const made = await post('/api/v1/me/link-codes', { galaxy_id: galaxy?.galaxy_id ?? null });
    const place = galaxy ? galaxy.name : 'any galaxy';
    const words = outcome();
    const title = h('h3', { class: 'sub-h', tabindex: '-1' }, `Your code for ${place}`);
    fill(codePlace, h('div', { class: 'stack' },
      title,
      h('p', { class: 'the-key' }, made.code),
      h('ol', { class: 'steps' },
        h('li', {}, `Log in to ${galaxy ? galaxy.name : 'your galaxy'} as the character you want to link.`),
        h('li', {}, 'Enter the code where the game asks for it, such as at a Shared Galaxies terminal.')),
      h('p', { class: 'note' }, `It links one character and works until ${exactly(made.expires_at_unix)}. Never enter a code that somebody else gave you: it would put your character on their Passport.`),
      h('div', { class: 'actions' },
        button('act', 'Copy the code', words, async () => {
          try {
            await navigator.clipboard.writeText(made.code);
            words.good('Copied.');
          } catch {
            words.good('Your browser did not allow that. Select the code above and copy it.');
          }
        }),
        button('text-btn', 'Close', words, async () => close())),
      words.element));
    title.focus();
    watch(made);
  }

  function close() {
    watching += 1;
    codePlace.replaceChildren();
  }

  /**
   * Reads the Passport again after the code `mine` is over. Then `words` says so, and learns whether
   * the page shows that answer or already a later one.
   */
  async function lookUp(mine, words, otherwise) {
    let isRead = true;
    const isLatest = await page.renew().catch(() => { isRead = false; });
    // The player may have a newer code by now.
    if (mine !== watching) return;
    if (isRead) {
      close();
      words(isLatest);
      return;
    }
    const said = outcome();
    fill(codePlace,
      h('p', { class: 'note' }, otherwise),
      button('act', 'Look again', said, () => lookUp(mine, words, otherwise)),
      said.element);
  }

  /** Looks until the code was used, closed or too old. */
  async function watch({ code_id: id, expires_at_unix: until }) {
    const mine = (watching += 1);
    while (mine === watching && codePlace.isConnected) {
      await new Promise((resolve) => setTimeout(resolve, LOOK_EVERY_MS));
      if (mine !== watching) return;
      if (document.hidden && now() < until) continue;
      const state = await get(`/api/v1/me/link-codes/${segment(id)}`).catch((error) => error);
      if (mine !== watching) return;
      if (state.status === 404 || (!state.used && now() >= until)) {
        // It may have been used while nobody looked here.
        await lookUp(mine,
          () => fill(codePlace, h('p', { class: 'note' }, 'This code does not work any more. If the character you entered it on is not on your Passport, get a new code.')),
          'This code does not work any more, and we could not look up whether it linked your character.');
        return;
      }
      if (!state.used) continue;
      await lookUp(mine,
        // Something that the player did since may have changed that again.
        (isLatest) => isLatest && page.said.good(`${state.linked} is linked. New characters start hidden, and those that come back are as you left them.`),
        `${state.linked} is linked, but we could not load your Passport again.`);
      return;
    }
  }

  // ----------------------------------------------------------- On its website

  /** Leaves for the galaxy's own page, where the player signs in and ticks characters. */
  const go = (id) => async () => {
    const { authorize_url: url } = await post('/api/v1/me/links', { galaxy_id: id });
    const link = page.owner().links.find((one) => one.galaxy_id === id);
    remembered.set(LINKING, JSON.stringify({ id, before: link?.refreshed_at_unix ?? 0 }));
    leaveFor(url);
  };

  // -------------------------------------------------------------------- List

  function row(galaxy, owner) {
    const { galaxy_id: id, name } = galaxy;
    const link = owner.links.find((one) => one.galaxy_id === id);
    const isOpen = galaxy.link_by_code || galaxy.link_by_website;
    const sr = () => h('span', { class: 'sr' }, ` of ${name}`);
    const about = [
      link && `Linked. Last confirmed ${exactly(link.refreshed_at_unix)}.`,
      !isOpen && 'No characters can be linked here now.',
    ].filter(Boolean).join(' ');
    return h('div', { class: 'galaxy-row' },
      h('div', {}, pennant(map, id), about && h('small', {}, about)),
      h('div', { class: 'ways' },
        galaxy.link_by_code && button('act', ['Link in game with a code', sr()], result, () => showCode(galaxy)),
        galaxy.link_by_website && button('act', ['Link on the galaxy’s website', sr()], result, go(id)),
        link && twice(`Unlink ${name}`, 'Unlink all its characters', result, async () => {
          await remove(`/api/v1/me/links/${segment(id)}`);
          await page.renew();
          page.said.good(`${name} is unlinked. Nobody sees its characters or their history, and linking them again brings back both.`);
        })));
  }

  function draw() {
    const owner = page.owner();
    const waiting = owner.unlinked.map(({ character, history }) => {
      const records = history.length === 1 ? 'one record' : `${history.length} records`;
      return h('li', {}, h('b', {}, character.name), ` of ${galaxyName(map, character.galaxy_id)}`,
        history.length > 0 && `, with ${records}`);
    });
    const events = owner.link_events.map(({ name, galaxy_id: id, event, at_unix: at }) =>
      h('li', {}, h('b', {}, name), ` of ${galaxyName(map, id)} ${EVENTS[event] ?? event}, ${exactly(at)}`));
    const lost = owner.link_events.some((one) => one.event === 'taken_over');
    // A galaxy that is not here any more can still be unlinked.
    const gone = owner.links.filter((link) => !map.has(link.galaxy_id));
    fill(list,
      [...map.values()].map((galaxy) => row(galaxy, owner)),
      gone.map(({ galaxy_id: id }) => row({ galaxy_id: id, name: id }, owner)),
      [...map.values()].some((galaxy) => galaxy.link_by_code) && h('div', { class: 'ways' },
        button('act', 'Get a code for any galaxy', result, () => showCode(null))),
      waiting.length > 0 && h('div', { class: 'stack' },
        h('h3', { class: 'sub-h' }, 'Unlinked characters'),
        h('ul', { class: 'plain' }, waiting),
        h('p', { class: 'note' }, 'Only you see these. Link one again, either way, and it comes back as it was.')),
      events.length > 0 && h('details', { open: lost }, h('summary', {}, 'What happened to your links'),
        h('ul', { class: 'plain' }, events),
        lost && h('p', { class: 'note' }, 'A character goes to another Passport when somebody who plays it links it there. If that was not you, change your game password and link it again with a new code.')));
  }

  const element = h('section', { class: 'tool', id: 'galaxies' },
    h('h2', {}, 'Your galaxies'),
    h('p', {}, 'Link the characters you play. New ones start hidden. Unlinking hides a character and what its galaxy verified, and changes nothing in the game.'),
    codePlace, list, result.element);
  return { element, draw };
}

/** What to say when a player comes back from a galaxy that was just linked or read again. */
export function comingBack(owner, map) {
  let left = {};
  try {
    left = JSON.parse(remembered.get(LINKING) || '{}');
  } catch {
    // Somebody else's note. It says nothing here.
  }
  forgetLinking();
  const link = owner.links.find((one) => one.galaxy_id === left.id);
  // Coming back without having finished changes nothing, and there is nothing to say about it.
  if (!link || link.refreshed_at_unix === left.before) return null;
  return [
    `${galaxyName(map, left.id)} is linked`,
    'New characters start hidden: only you see them. Show the ones you want on your Passport with their switch.',
  ];
}

export const forgetLinking = () => remembered.set(LINKING, '');

// The datapad, for everyone and for its owner. Both are drawn here, so that "as others see it" is
// what others see.

import { segment } from './api.js';
import { drawing, h } from './dom.js';
import { colour, galaxyName } from './galaxies.js';
import { interestChip } from './tags.js';

const words = (passport) => `In ${passport.display_name}’s words`;

/** Who says so, in text as well as by the border. */
function source(entry, passport, map) {
  const { provenance } = entry;
  const said = {
    origin: () => `Verified by ${galaxyName(map, provenance.galaxy_id)}`,
    shared_spaces: () => 'Recorded by Shared Spaces',
    self_authored: () => words(passport),
  }[provenance.kind]?.() ?? 'Of unknown origin';
  return entry.when ? `${said} · ${entry.when}` : said;
}

/** `aside` is only for the owner: a note that goes with an entry, or a way to remove it. */
export function historyRow(entry, passport, map, aside) {
  const own = entry.provenance.kind === 'self_authored';
  const row = h(
    'li',
    { class: own ? 'self' : null },
    h('b', {}, entry.title),
    h('span', { class: 'by' }, source(entry, passport, map)),
    aside,
  );
  return entry.provenance.kind === 'origin' ? colour(row, map, entry.provenance.galaxy_id) : row;
}

function characterRow(character, map) {
  const { galaxy_id: galaxy, name, title } = character;
  const said = [galaxyName(map, galaxy), title].filter(Boolean).join(' · ');
  return colour(h('li', {}, h('div', {}, h('b', {}, name), h('span', {}, said))), map, galaxy);
}

/**
 * `owner` replaces the rows that only an owner has more to say about: `{ characters, history }`,
 * both lists of elements.
 */
export function datapad(passport, map, owner) {
  const characters = owner?.characters ?? passport.characters.map((one) => characterRow(one, map));
  const history = owner?.history ?? passport.history.map((entry) => historyRow(entry, passport, map));
  const fact = (name, content) => h('div', {}, h('dt', {}, name), h('dd', {}, content));
  const facts = [
    passport.plays_as.length > 0 &&
      fact('Plays as', passport.plays_as.map((one) => h('span', { class: 'chip' }, one))),
    passport.interests.length > 0 &&
      fact('Interests', passport.interests.map((one) => interestChip(one, map))),
    passport.around && fact('Around', passport.around),
    passport.communities.length > 0 &&
      fact('Communities', passport.communities.flatMap((one, at) => [
        at > 0 && h('span', { 'aria-hidden': 'true' }, '·'),
        h('a', { href: `/communities/${segment(one.slug)}` }, one.name),
      ])),
  ].filter(Boolean);
  return h('article', { class: 'datapad shadow', 'aria-labelledby': 'who' },
    h('div', { class: 'cham' }, h('div', { class: 'cham-in body' },
      h('div', { class: 'pad-top', 'aria-hidden': 'true' },
        h('span', { class: 'lamp' }), h('span', { class: 'pad-name' }, 'Passport'),
        h('span', { class: 'grille' }), drawing('glyphs', 'glyphs')),
      h('div', { class: 'screen' },
        h('div', { class: 'id' },
          h('div', { class: 'face' }, drawing('bust', null, '0 0 40 40')),
          h('div', {},
            passport.role && h('p', { class: 'kicker' }, passport.role),
            h('h1', { class: 'who', id: 'who' }, passport.display_name),
            passport.tagline && h('p', { class: 'line' }, passport.tagline))),
        facts.length > 0 && h('dl', { class: 'rows-kv' }, facts),
        characters.length > 0 && [
          h('h2', { class: 'pad-h' }, 'Characters'),
          h('ul', { class: 'chars' }, characters),
        ],
        history.length > 0 && [
          h('h2', { class: 'pad-h' }, 'History'),
          h('ul', { class: 'history' }, history),
          h('p', { class: 'key' },
            h('span', {}, 'Verified by a galaxy or recorded by the network'),
            h('span', { class: 'd' }, 'Said by the player')),
        ],
        !characters.length && !history.length && !facts.length &&
          h('p', { class: 'pad-h note' }, `${passport.display_name} has not put anything here yet.`)),
      h('div', { class: 'pad-keys', 'aria-hidden': 'true' }, h('i'), h('i'), h('i'), h('span', { class: 'grille' })))));
}

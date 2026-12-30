// Interests: those of the whole network, and each galaxy's own as `<galaxy>/<name>`.

import { address } from './api.js';
import { h } from './dom.js';
import { colour, galaxyName } from './galaxies.js';

const NAME = /^[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?$/;

/** What a galaxy calls one of its own interests: `harbor-days` is "Harbor days". */
const labelOf = (name) => `${name.charAt(0).toUpperCase()}${name.slice(1).replaceAll('-', ' ')}`;

/** What a player typed, in the form a tag has it. It can be empty. */
export const nameFrom = (typed) =>
  typed.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-/, '').slice(0, 32).replace(/-$/, '');

/** The galaxy that a tag belongs to, or null for the network's. */
export const galaxyOf = (id) => (id.includes('/') ? id.slice(0, id.indexOf('/')) : null);

/** The tag with this ID if it is one that a galaxy on this network can have, or null. */
export function galaxyTag(id, map) {
  const galaxy = galaxyOf(id);
  const name = id.slice((galaxy ?? '').length + 1);
  return galaxy !== null && map.has(galaxy) && NAME.test(name) ? { id, label: labelOf(name) } : null;
}

/** The label, with the galaxy's name in front if the tag is its own. */
export function fullLabel({ id, label }, map) {
  const galaxy = galaxyOf(id);
  return galaxy === null ? label : `${galaxyName(map, galaxy)}: ${label}`;
}

/** An interest as a way to the people who share it. */
export function interestChip(tag, map) {
  const galaxy = galaxyOf(tag.id);
  const href = address('/communities', { kind: 'people', tag: tag.id });
  const chip = h('a', { class: galaxy === null ? 'chip' : 'chip gx', href }, fullLabel(tag, map));
  return galaxy === null ? chip : colour(chip, map, galaxy);
}

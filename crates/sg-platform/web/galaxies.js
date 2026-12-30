// Every galaxy appears with its colour, its pennant and its name. Colours come from the API.

import { get } from './api.js';
import { h } from './dom.js';

const GROUND = [0x0c, 0x09, 0x06];
const READABLE = 4.5;

let known;

/** All galaxies by ID. Asked for once per page. */
export function galaxies() {
  known ??= get('/api/v1/galaxies').then(
    (list) => new Map(list.map((galaxy) => [galaxy.galaxy_id, galaxy])),
    (error) => {
      known = undefined;
      throw error;
    },
  );
  return known;
}

const nameOf = (map, id) => map.get(id)?.name ?? id;
export { nameOf as galaxyName };

function luminance(rgb) {
  const [r, g, b] = rgb.map((value) => {
    const part = value / 255;
    return part <= 0.04045 ? part / 12.92 : ((part + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

const contrast = (a, b) => {
  const [low, high] = [luminance(a), luminance(b)].sort((x, y) => x - y);
  return (high + 0.05) / (low + 0.05);
};

/** The colour, made lighter until text in it can be read on the panel ground. */
export function readable(color) {
  if (!/^#[0-9a-f]{6}$/i.test(color ?? '')) return null;
  let rgb = [1, 3, 5].map((at) => parseInt(color.slice(at, at + 2), 16));
  while (contrast(rgb, GROUND) < READABLE) rgb = rgb.map((value) => Math.ceil(value + (255 - value) * 0.1));
  return `rgb(${rgb.join(' ')})`;
}

/** Gives an element and what is in it the galaxy's colour. Without a galaxy it is the network's gold. */
export function colour(element, map, id) {
  const color = readable(map.get(id)?.color);
  if (color) element.style.setProperty('--g', color);
  return element;
}

/** Pennant, colour and name. `rest` follows the name, like a member count. */
export const pennant = (map, id, rest) =>
  colour(h('span', { class: 'gx' }, `${nameOf(map, id)}${rest ? ` ${rest}` : ''}`), map, id);

/** Fills a `<select>` that already has its "any" option, and keeps what was chosen. */
export function offer(select, map, chosen, only = () => true) {
  for (const galaxy of map.values()) {
    if (only(galaxy)) select.append(h('option', { value: galaxy.galaxy_id }, galaxy.name));
  }
  if (map.has(chosen)) select.value = chosen;
}

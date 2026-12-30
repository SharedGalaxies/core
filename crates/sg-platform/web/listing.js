// The four kinds of listing, as the directory and a community's own page show them.

import { segment } from './api.js';
import { h, outside } from './dom.js';
import { galaxyName, pennant } from './galaxies.js';
import { now, when } from './time.js';
import { count } from './ui.js';

export const KINDS = {
  guild: 'Guild',
  discord: 'Discord',
  playgroup: 'Playgroup',
  looking_for: 'Looking for',
};

export const pageOf = (listing) => `/communities/${segment(listing.slug)}`;
export const calendarOf = (listing) =>
  nextSession(listing) ? `/api/v1/communities/${segment(listing.slug)}/next.ics` : null;

export const nextSession = ({ detail }) => (detail.next_sessions ?? []).find((at) => at > now());

/** Who vouches for a listing, in the words of its kind. */
export function byline(listing, map) {
  const { detail, posted_by: person } = listing;
  const by = person.name || person.handle;
  if (detail.kind === 'discord') return `${listing.blurb} Listed by ${by}.`.trim();
  if (detail.kind === 'looking_for') {
    const on = detail.galaxies.length
      ? detail.galaxies.map((id) => galaxyName(map, id)).join(', ')
      : 'Any galaxy';
    return `${listing.blurb} Posted by ${by}. ${on}.`.trim();
  }
  return listing.blurb;
}

/** Galaxies that a Discord says it is for and that have not said so themselves. */
export const listedFor = (detail) => detail.galaxies.filter((id) => !detail.confirmed_by.includes(id));

/** Galaxies, members and dates. */
export function where(listing, map) {
  const { detail } = listing;
  switch (detail.kind) {
    case 'guild':
      if (!detail.chapters.length) return [h('span', {}, 'No chapter confirmed yet')];
      return detail.chapters.map((chapter) => pennant(map, chapter.galaxy_id, chapter.members.toLocaleString('en')));
    case 'discord':
      return [
        detail.members !== null && h('span', {}, count(detail.members, 'member', 'members')),
        listedFor(detail).map((id) => pennant(map, id)),
        detail.confirmed_by.map((id) => {
          const mark = pennant(map, id);
          mark.prepend('Confirmed by ');
          return mark;
        }),
      ];
    case 'playgroup': {
      const next = nextSession(listing);
      return [
        detail.galaxies.map((id) => pennant(map, id)),
        detail.cadence && h('span', {}, detail.cadence),
        next && h('span', {}, `Next: ${when(next)}`),
      ];
    }
    default:
      return detail.galaxies.map((id) => pennant(map, id));
  }
}

const NUMBERS = ['no', 'one', 'two', 'three', 'four', 'five', 'six', 'seven', 'eight', 'nine'];

/** "One roster, three chapters", which is what makes a guild one guild across galaxies. */
export function roster({ detail }) {
  const { length } = detail.chapters;
  return `One roster, ${NUMBERS[length] ?? length} ${length === 1 ? 'chapter' : 'chapters'}`;
}

export const invitation = (listing) =>
  outside(listing.detail.invite_url, 'Open in Discord', h('span', { class: 'sr' }, `: ${listing.name}`));

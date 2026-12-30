// What a Shared Space needs, and how each galaxy stands with that.

/** Everything that a galaxy or a client lacks, by name. */
export const names = ({ requirements = [], asset_packs: packs = [] }) => [...requirements, ...packs].join(', ');

export const lacks = (missing) => Boolean(missing && names(missing));

export const canJoin = ({ allowed, support }) =>
  allowed && ['can_enter', 'depends_on_client', 'spectator_only'].includes(support.kind);

/** How a galaxy's players stand with a room, for whoever makes it. */
export function standing({ allowed, support }) {
  const against = [
    support.kind === 'unsupported' && `doesn’t support ${names(support.galaxy)}`,
    !allowed && 'doesn’t let its players in',
  ].filter(Boolean);
  if (against.length) {
    const client = support.kind === 'depends_on_client' ? support : support.client;
    const also = lacks(client) ? ` Its players also need the right version of ${names(client)}.` : '';
    return `${against.join(', and ')}.${also}`;
  }
  if (support.kind === 'spectator_only') {
    return `can watch. To take part it lacks ${[support.galaxy, support.client].filter(lacks).map(names).join(', ')}.`;
  }
  if (support.kind === 'depends_on_client') return `can enter with the right version of ${names(support)}.`;
  return support.kind === 'can_enter' ? 'can enter.' : 'lets its players in.';
}

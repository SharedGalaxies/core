// `/passport` is one's own Passport or the way to get one. `/passport/{handle}` is anyone's.

import { get, here, segment } from './api.js';
import { fill, h } from './dom.js';
import { galaxies } from './galaxies.js';
import { forgetLinking } from './passport-links.js';
import { banner, ownerPage } from './passport-owner.js';
import { arrivalWords, chooseHandle, codeFromMail, doors, mailPanel } from './passport-sign-in.js';
import { datapad } from './passport-view.js';
import { maybeSession, session } from './shell.js';
import { empty, load } from './ui.js';

const region = document.getElementById('passport');
const handle = here();

/** How a link can end other than well. The code comes from the Platform's own redirect. */
const FAILED = {
  denied: ['Nothing was linked', 'You said no at the galaxy, so it told us nothing. You can link it whenever you like.'],
  expired: ['That took too long', 'A link has to be finished within ten minutes, and only once. Nothing was linked. Start again below.'],
  other_session: ['Started somewhere else', 'This link was started in another browser or before you signed in again. Nothing was linked. Start again here.'],
  not_signed_in: ['You were signed out', 'We could not tell whose Passport to link to, so nothing was linked. Sign in and start again.'],
  galaxy_refused: ['The galaxy said no', 'It did not accept the request, and nothing was linked. Try again, and tell the galaxy’s team if it keeps happening.'],
  galaxy_closed: ['This galaxy cannot be linked', 'It has closed or does not offer linking. Nothing was linked.'],
  galaxy_unavailable: ['The galaxy did not answer', 'It may be down for a while. Nothing was linked. Try again later.'],
  invalid_answer: ['We could not read the answer', 'The galaxy sent something that does not add up, so we kept none of it. Its team can find out why.'],
  too_many_characters: ['Too many characters', 'One game account can link up to 64. Nothing was changed. Start again and tick fewer at the galaxy.'],
  superseded: ['A later choice counts', 'You unlinked this galaxy, or linked it again, before it answered. So its answer linked nothing. Start again if you still want the link.'],
  internal: ['Something went wrong here', 'That was our side, not the galaxy’s. Nothing was linked. Try again in a moment.'],
};

/** What the address says about where the player comes from. Reloading or sharing the page does not
    say it again. */
function arrival() {
  const code = codeFromMail();
  if (code) return mailPanel(code);
  const query = new URLSearchParams(location.search);
  const [link, signIn] = [query.get('link'), query.get('sign_in')];
  if (!link && (!signIn || signIn === 'new')) return null;
  history.replaceState(null, '', location.pathname);
  forgetLinking();
  if (!link) return banner(...arrivalWords(signIn));
  return banner(...(Object.hasOwn(FAILED, link) ? FAILED[link] : FAILED.internal));
}

async function someone(map) {
  const passport = await get(`/api/v1/passports/${segment(handle)}`).catch((error) => {
    if (error.status === 404) return null;
    throw error;
  });
  return () => {
    if (!passport) {
      fill(region, empty('No Passport here', 'Nobody uses this handle, or its owner has not published their Passport.',
        h('a', { class: 'act', href: '/passport' }, 'Go to your own')));
      return;
    }
    document.title = `${passport.display_name} · Shared Galaxies`;
    fill(region, h('div', { class: 'passport alone' }, datapad(passport, map)));
  };
}

const said = arrival();
/** Somebody proved who they are and has yet to choose a handle. */
const isNew = new URLSearchParams(location.search).get('sign_in') === 'new';

load(
  region,
  async () => {
    const [map, owner] = await Promise.all([galaxies(), handle ? maybeSession() : session()]);
    if (owner && (!handle || handle === owner.as_others_see_it.handle)) {
      const tags = await get('/api/v1/tags');
      return () => ownerPage(region, owner, map, tags, said);
    }
    if (handle) return someone(map);
    return async () => {
      const place = h('div');
      if (isNew && await chooseHandle(place)) {
        fill(region, place);
        return;
      }
      await doors(place);
      fill(region, said ?? (isNew && banner(...arrivalWords('sign_in_expired'))), place);
    };
  },
  (show) => show(),
  'Reading the Passport',
);

// Signing in, and creating an account for somebody who has just proved who they are. There is no
// password anywhere.

import { get, post } from './api.js';
import { fill, h } from './dom.js';
import { finishEmail, ways } from './sign-in-methods.js';
import { button, field, form, input, outcome } from './ui.js';

/** How a sign-in can end other than well. The code comes from the Platform's own redirect. */
const FAILED = {
  sign_in_expired: ['That took too long', 'Signing in has to be finished within ten minutes, in the browser where you started. Start again.'],
  denied: ['You were not signed in', 'You said no over there, so nothing happened here. Try again whenever you like.'],
  refused: ['That was refused', 'The other side did not accept the request. Try again, or use another way.'],
  method_unavailable: ['This way is closed', 'It is not offered here any more. Use another way.'],
  no_answer: ['No answer', 'The other side may be down for a while. Try again later, or use another way.'],
  invalid_answer: ['We could not read the answer', 'The other side sent something that does not add up, so we used none of it. Try another way.'],
  too_many_characters: ['Too many characters', 'One game account can link up to 64. Start again and tick fewer at the galaxy.'],
  not_signed_in: ['You were signed out', 'We could not tell whose account this is for, so nothing was added. Sign in and start again.'],
  method_in_use: ['Already in use', 'This belongs to another account here, so it was not added to yours. If that account is yours too, remove it there first.'],
  unknown_passkey: ['We do not know this passkey', 'Nobody signs in with it any more. Use another way, or create an account.'],
  internal: ['Something went wrong here', 'That was our side. Nothing was changed. Try again in a moment.'],
};

/** Title and words for what a redirect says of a sign-in, or `null` if it says nothing. */
export function arrivalWords(code) {
  if (code === 'attached') return ['Added', 'You can sign in this way from now on.'];
  return Object.hasOwn(FAILED, code) ? FAILED[code] : FAILED.internal;
}

/** The code of a mail that this page was opened from. It is taken out of the address at once. */
export function codeFromMail() {
  const [, code] = /^#email=([A-Za-z0-9-]+)$/.exec(location.hash) ?? [];
  if (code) history.replaceState(null, '', location.pathname);
  return code ?? null;
}

/** Waits for a press, so that a program that opens the links in mail uses nothing up. */
export function mailPanel(code) {
  const said = outcome();
  return h('section', { class: 'banner' },
    h('h2', {}, 'One more step'),
    h('p', {}, 'You opened the link from our mail. Go on only if you asked for it yourself, in this browser.'),
    h('div', { class: 'actions' }, button('btn', 'Go on', said, () => finishEmail(code))),
    said.element);
}

const intro = (title, words) =>
  h('div', { class: 'intro' }, h('h1', { class: 'display' }, title), h('p', { class: 'lede' }, words));

export async function doors(region) {
  const offered = await get('/api/v1/sign-in');
  fill(
    region,
    intro('Passport', 'One profile for who you are on every galaxy you play. You choose what is on it, and your characters stay hidden until you show them.'),
    h('section', { class: 'tool sign-in' },
      h('h2', {}, 'Sign in or create a Passport'),
      h('p', {}, 'It is the same step for both. We never ask for a password, and you need no Passport to play.'),
      ways(offered, '/api/v1/sign-in')),
  );
}

/** The step between proving who one is and having an account. Returns whether there is one to do. */
export async function chooseHandle(region) {
  const held = await get('/api/v1/sign-in/held').catch((error) => {
    if (error.status === 404) return null;
    throw error;
  });
  if (!held) return false;
  const { characters, label, provider } = held;
  const who = label ? `${provider} (${label})` : provider;
  const names = characters.join(', ');
  fill(
    region,
    intro('Welcome', `You are new here. From now on you sign in with ${who}, and you can add other ways later.`),
    h('section', { class: 'tool sign-in' },
      h('h2', {}, 'Choose your handle'),
      names && h('p', {}, `These characters come along, and only you see them until you show them: ${names}.`),
      form(
        [
          field('Handle', input('handle', {
            required: true, minlength: '3', maxlength: '24', pattern: '[a-z0-9\\-]+', autocomplete: 'off',
            autocapitalize: 'none', spellcheck: 'false', value: held.suggested_handle,
          }), '3 to 24 characters: a-z, 0-9 and hyphens. It is the address of your Passport.'),
          field('Name', input('name', { maxlength: '40', autocomplete: 'off', value: characters[0] ?? '' }), 'How others see you. You can change it later.'),
        ],
        'Create my Passport',
        async ({ handle, name }) => {
          await post('/api/v1/accounts', { held_id: held.held_id, handle, display_name: name || null });
          location.assign('/passport');
        },
      ),
      h('p', { class: 'note' }, 'You have a Passport already? ', h('a', { href: '/passport' }, 'Sign in the way you did before'), ' and add this one there.')),
  );
  return true;
}

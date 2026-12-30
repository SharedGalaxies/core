// The ways to sign in. The same ones make an account, open it again and are added to it.

import { ApiError, post } from './api.js';
import { fill, h } from './dom.js';
import { button, field, form, input, outcome } from './ui.js';

const FINISH = '/api/v1/sign-in/finish';

/** Where the page goes from here. The address says what to say there. */
const NEXT = {
  signed_in: '/passport',
  attached: '/passport?sign_in=attached',
  choose_handle: '/passport?sign_in=new',
};

async function finish(answer) {
  const { outcome: next } = await post(FINISH, answer);
  location.assign(NEXT[next] ?? NEXT.signed_in);
}

/** Finishes with the code from a mail. */
export const finishEmail = (code) => finish({ method: 'email', code });

/** Leaves for the page of a provider or a galaxy. */
export function leaveFor(url) {
  if (!/^https?:$/.test(new URL(url).protocol)) throw new Error('not a web address');
  location.assign(url);
}

// ------------------------------------------------------------------ Passkeys

const bytes = (text) =>
  Uint8Array.from(atob(text.replaceAll('-', '+').replaceAll('_', '/')), (one) => one.charCodeAt(0));
const text = (buffer) =>
  btoa(String.fromCharCode(...new Uint8Array(buffer))).replaceAll('+', '-').replaceAll('/', '_').replaceAll('=', '');

const refuse = (words) => new ApiError(0, 'passkey', words);

/** Asks the browser, and turns its reasons for a no into words. */
async function ask(request) {
  try {
    const credential = await request();
    if (credential) return credential;
  } catch (error) {
    if (error.name === 'InvalidStateError') throw refuse('This device already has a passkey for your account.');
    if (error.name !== 'NotAllowedError' && error.name !== 'AbortError') {
      throw refuse('This browser could not use a passkey here. Try another way.');
    }
  }
  throw refuse('No passkey was used. Try again whenever you like.');
}

const known = (ids) => ids.map((id) => ({ type: 'public-key', id: bytes(id) }));

async function usePasskey(path) {
  const start = await post(path, { method: 'passkey' });
  const { id, response } = await ask(() => navigator.credentials.get({
    publicKey: {
      challenge: bytes(start.challenge),
      rpId: start.site_id,
      userVerification: 'required',
    },
  }));
  await finish({
    method: 'passkey',
    credential_id: id,
    client_data: text(response.clientDataJSON),
    authenticator_data: text(response.authenticatorData),
    signature: text(response.signature),
    user_handle: text(response.userHandle ?? new ArrayBuffer(0)),
  });
}

async function makePasskey(path, name) {
  const start = await post(path, { method: 'new_passkey' });
  const { response } = await ask(() => navigator.credentials.create({
    publicKey: {
      challenge: bytes(start.challenge),
      rp: { id: start.site_id, name: 'Shared Galaxies' },
      user: { id: bytes(start.user_id), name, displayName: name },
      pubKeyCredParams: start.algorithms.map((alg) => ({ type: 'public-key', alg })),
      excludeCredentials: known(start.known),
      authenticatorSelection: { residentKey: 'required', requireResidentKey: true, userVerification: 'required' },
      attestation: 'none',
    },
  }));
  await finish({
    method: 'new_passkey',
    client_data: text(response.clientDataJSON),
    authenticator_data: text(response.getAuthenticatorData()),
  });
}

// --------------------------------------------------------------------- Email

function emailWay(path) {
  const place = h('div');
  const write = form(
    [field('Email address', input('address', { type: 'email', autocomplete: 'email', required: true, maxlength: '254' }))],
    'Send me a code',
    async ({ address }) => {
      await post(path, { method: 'email', address });
      const code = input('code', { autocomplete: 'one-time-code', autocapitalize: 'characters', spellcheck: 'false', required: true });
      fill(place, form(
        [
          h('p', {}, `If ${address} is right, a mail with a code is on its way. It works for ten minutes, in this browser.`),
          field('Code from the mail', code),
        ],
        'Go on',
        (values) => finishEmail(values.code),
      ), button('text-btn', 'Use another address', null, async () => fill(place, write)));
      code.focus();
    },
  );
  return fill(place, write);
}

// ----------------------------------------------------------------------- All

/**
 * Every way that `offered` has. `path` says whether this signs in or adds to the account that is
 * signed in, which has `name`.
 */
export function ways(offered, path, name) {
  const adding = Boolean(name);
  const said = outcome();
  const go = (method) => async () => leaveFor((await post(path, method)).authorize_url);
  const group = (...buttons) => h('div', { class: 'ways' }, buttons);
  const verb = adding ? 'Add' : 'Continue with';
  const passkeys = offered.passkeys && 'credentials' in navigator;
  return [
    group(
      offered.providers.map((one) =>
        button('act', `${verb} ${one.name}`, said, go({ method: 'external', provider_id: one.id }))),
      passkeys && !adding && button('act', 'Use a passkey', said, () => usePasskey(path)),
      passkeys && button('act', adding ? 'Add a passkey' : 'Create a passkey', said, () => makePasskey(path, name ?? 'Shared Galaxies')),
    ),
    offered.galaxies.length > 0 && h('div', { class: 'stack' },
      h('h3', { class: 'sub-h' }, adding ? 'A galaxy you play on' : 'Or with a galaxy you play on'),
      h('p', { class: 'note' }, 'You sign in on the galaxy’s own site and choose which characters come along. Whoever runs that galaxy could then sign in here as you, so pick one you trust, and keep another way in for the day it closes.'),
      group(offered.galaxies.map((one) =>
        button('act', `${verb} ${one.name}`, said, go({ method: 'origin', galaxy_id: one.id }))))),
    offered.email && h('div', { class: 'stack' },
      h('h3', { class: 'sub-h' }, adding ? 'An email address' : 'Or by email'),
      emailWay(path)),
    said.element,
  ];
}

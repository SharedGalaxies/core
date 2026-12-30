// Comes to the Passport page as somebody new, and does there what an owner does with sign-in
// methods and links.
// Usage: node sign_in_and_link.mjs <folder of web/> <address> <file with the mailed code> <token>

import { strict as assert } from 'node:assert';
import { createHash, generateKeyPairSync, randomBytes, sign } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

import { cookies, nothingBroke, open, until } from './browser.mjs';

const [folder, base, inbox, token] = process.argv.slice(2);
const { fetch: plainFetch } = globalThis;
const PAGE = '<div id="passport"></div><span id="inbox-count"></span><div id="notices"></div>';

let visits = 0;
/** Loads the page as a browser does, with nothing left of the modules of the page before. */
async function visit(address, change = () => {}) {
  open(base, cookies(), address, PAGE);
  change();
  visits += 1;
  const copy = `${folder}/visit-${visits}`;
  mkdirSync(copy);
  for (const name of readdirSync(folder)) {
    if (/\.(js|json)$/.test(name)) copyFileSync(`${folder}/${name}`, `${copy}/${name}`);
  }
  await import(pathToFileURL(`${copy}/passport.js`));
}
const page = () => document.body.textContent;
const says = (words) => until(`saying "${words}"`, () => page().includes(words));
/** Presses the button that begins with these words. */
async function press(words, inside = () => document.body) {
  const found = await until(`offering "${words}"`, () =>
    inside().querySelectorAll('button').find((one) => !one.disabled && one.textContent.startsWith(words)));
  found.act('click');
}
async function send(name, value) {
  const input = await until(`asking for the ${name}`, () => document.body.querySelector(`[name="${name}"]`));
  input.value = value;
  assert.ok(input.closest('form').submit());
}
const leftFor = (address) => until(`leaving for ${address}`, () =>
  `${location.pathname}${location.search}` === address);

// ------------------------------------------------------------------ Somebody new

await visit('/passport');
await says('Sign in or create a Passport');
await send('address', 'mirren@example.org');
await says('a mail with a code is on its way');
const code = await until('getting the mail', () => existsSync(inbox) && readFileSync(inbox, 'utf8'));

// The link in the mail does nothing by itself, and its code does not stay in the address.
await visit(`/passport#email=${code}`);
await says('You opened the link from our mail');
assert.equal(location.hash, '');
await press('Go on');
await until('leaving to choose a handle', () => location.search === '?sign_in=new');

await visit('/passport?sign_in=new');
await says('Choose your handle');
await says('Email (mirren@example.org)');
await send('handle', 'mirren');
await leftFor('/passport');

await visit('/passport');
await says('How you sign in');
await says('This is your only way in.');

// ------------------------------------------------------------------ Links

const inTheGame = async (typed) => {
  const claim = { code: typed, canonical_character_id: '501', display_name: 'Mirren Vos' };
  const answer = await plainFetch(`${base}/api/v1/origin/link-claim`, {
    method: 'POST',
    headers: { authorization: `Bearer ${token}`, 'sg-origin-galaxy': 'lowlight', 'content-type': 'application/json' },
    body: JSON.stringify(claim),
  });
  assert.ok(answer.ok, await answer.text());
};
const galaxies = () => document.getElementById('galaxies');
const lowlight = () => galaxies().querySelectorAll('.galaxy-row').find((row) => row.textContent.includes('Lowlight'));
const typeTheCode = async () => {
  await press('Link in game with a code', lowlight);
  const shown = await until('showing the code', () => galaxies().querySelector('.the-key'));
  assert.match(shown.textContent, /^SG-[0-9A-Z]{4}-[0-9A-Z]{4}$/);
  await inTheGame(shown.textContent);
  await until('noticing it', () => !galaxies().querySelector('.the-key'));
};

await until('listing the galaxies', () => lowlight());
assert.ok(!page().includes('Link on the galaxy’s website'), 'no galaxy here has one');
await typeTheCode();
await says('Mirren Vos is linked.');
await says('Hidden. Only you see it.');
await press('Unlink Lowlight', lowlight);
await press('Unlink all its characters', lowlight);
await says('Lowlight is unlinked.');
await says('Unlinked characters');
await typeTheCode();
await until('bringing them back', () => !page().includes('Unlinked characters'));
await says('Mirren Vos is linked.');
assert.ok(!page().includes('Unlinked characters'));

// A code that no galaxy is named for.
await press('Get a code for any galaxy');
await says('Your code for any galaxy');
await press('Close');

// A player who comes back after the code has run out finds what it did meanwhile.
await press('Unlink Lowlight', lowlight);
await press('Unlink all its characters', lowlight);
await says('Unlinked characters');
const { fetch: pageFetch } = globalThis;
const json = (body, status) => Promise.resolve(new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } }));
let isAway = true;
globalThis.fetch = (address, ...rest) => {
  if (String(address).includes('/me/link-codes/')) return json({ code: 'not_found', message: 'Not found' }, 404);
  if (isAway && String(address).endsWith('/me/passport')) return json({ code: 'internal', message: 'Away' }, 500);
  return pageFetch(address, ...rest);
};
await typeTheCode();
await says('we could not look up whether it linked your character');
assert.ok(page().includes('Unlinked characters'));
isAway = false;
await press('Look again');
await says('If the character you entered it on is not on your Passport');
await until('showing what it linked', () => !page().includes('Unlinked characters'));

// The Passport cannot be loaded after a code was used.
await press('Unlink Lowlight', lowlight);
await press('Unlink all its characters', lowlight);
await says('Unlinked characters');
isAway = true;
globalThis.fetch = (address, ...rest) => (isAway && String(address).endsWith('/me/passport')
  ? json({ code: 'internal', message: 'Away' }, 500)
  : pageFetch(address, ...rest));
await typeTheCode();
await says('Mirren Vos is linked, but we could not load your Passport again.');
isAway = false;
await press('Look again');
await until('showing it as linked', () => !page().includes('Unlinked characters'));
assert.ok(!page().includes('we could not load'));

// The Passport takes its time after a code has run out, and the player gets another one meanwhile.
await press('Unlink Lowlight', lowlight);
await press('Unlink all its characters', lowlight);
await says('Unlinked characters');
let goOn;
const wait = new Promise((resolve) => { goOn = resolve; });
let isAsked = false;
let isOver = true;
globalThis.fetch = async (address, ...rest) => {
  if (isOver && String(address).includes('/me/link-codes/')) return json({ code: 'not_found', message: 'Not found' }, 404);
  const answer = await pageFetch(address, ...rest);
  if (!isOver || isAsked || !String(address).endsWith('/me/passport')) return answer;
  isAsked = true;
  await wait;
  return answer;
};
await press('Get a code for any galaxy');
const first = await until('showing a code', () => galaxies().querySelector('.the-key')?.textContent);
await until('looking what became of it', () => isAsked);
isOver = false;
await press('Get a code for any galaxy');
const newer = await until('showing the newer code', () => {
  const shown = galaxies().querySelector('.the-key')?.textContent;
  return shown !== first && shown;
});
// The newer code links the character before the answer to the older question arrives.
assert.ok(page().includes('Unlinked characters'));
await inTheGame(newer);
await until('showing it as linked', () => !page().includes('Unlinked characters'));
goOn();
await new Promise((resolve) => setTimeout(resolve, 50));
assert.ok(!page().includes('Unlinked characters'));
assert.ok(!page().includes('This code does not work any more'));

// Two codes are asked for at nearly the same time, and the first answer takes longer.
let letGo;
const held = new Promise((resolve) => { letGo = resolve; });
const made = [];
globalThis.fetch = async (address, ...rest) => {
  const answer = await pageFetch(address, ...rest);
  if (!String(address).endsWith('/me/link-codes')) return answer;
  made.push((await answer.clone().json()).code);
  if (made.length === 1) await held;
  return answer;
};
await press('Get a code for any galaxy');
await press('Link in game with a code', lowlight);
await until('making the first code', () => made.length === 1);
letGo();
await until('making the second', () => made.length === 2);
await says('Your code for Lowlight');
await new Promise((resolve) => setTimeout(resolve, 50));
assert.equal(galaxies().querySelector('.the-key')?.textContent, made[1]);
await press('Close');
globalThis.fetch = pageFetch;

// A character that is linked is confirmed by a code, and unlinked before the page has read that.
let goOnReading;
const reading = new Promise((resolve) => { goOnReading = resolve; });
let isReading = false;
globalThis.fetch = async (address, ...rest) => {
  const answer = await pageFetch(address, ...rest);
  if (isReading || !String(address).endsWith('/me/passport')) return answer;
  isReading = true;
  await reading;
  return answer;
};
await press('Link in game with a code', lowlight);
await inTheGame(await until('showing the code', () => galaxies().querySelector('.the-key')?.textContent));
await until('reading the Passport', () => isReading);
await press('Unlink Lowlight', lowlight);
await press('Unlink all its characters', lowlight);
await says('Lowlight is unlinked.');
goOnReading();
await until('closing the code', () => !galaxies().querySelector('.the-key'));
assert.ok(page().includes('Unlinked characters'));
assert.ok(!page().includes('Mirren Vos is linked.'));
globalThis.fetch = pageFetch;
await typeTheCode();
await says('Mirren Vos is linked.');

// The Passport is published and cannot be read again right after that.
globalThis.fetch = (address, options, ...rest) => (String(address).endsWith('/me/passport') && (options?.method ?? 'GET') === 'GET'
  ? json({ code: 'internal', message: 'Away' }, 500)
  : pageFetch(address, options, ...rest));
await press('Publish my Passport');
await says('Your Passport is public');
await press('Take it down');
await says('Only you can see this Passport');
globalThis.fetch = pageFetch;

// The answer to an earlier change arrives after that, and the Passport cannot be read again.
let answerNow;
const slow = new Promise((resolve) => { answerNow = resolve; });
const changes = [];
let isUnread = false;
let refused = 0;
globalThis.fetch = async (address, options, ...rest) => {
  if (!String(address).endsWith('/me/passport')) return pageFetch(address, options, ...rest);
  if (options?.method === 'PATCH') {
    const answer = await pageFetch(address, options, ...rest);
    if (changes.push(answer) === 1) await slow;
    return answer;
  }
  if (!isUnread) return pageFetch(address, options, ...rest);
  refused += 1;
  return json({ code: 'internal', message: 'Away' }, 500);
};
await send('tagline', 'Plays every night');
await until('saving the first change', () => changes.length === 1);
await press('Publish my Passport');
await says('Your Passport is public');
isUnread = true;
answerNow();
await until('trying to read the Passport', () => refused === 1);
await new Promise((resolve) => setTimeout(resolve, 50));
assert.ok(page().includes('Your Passport is public'));
globalThis.fetch = pageFetch;
await press('Take it down');
await says('Only you can see this Passport');

// Each way to link says for which galaxy it is, to those who cannot see where its button stands.
await visit('/passport', () => {
  const { fetch: whole } = globalThis;
  globalThis.fetch = async (address, ...rest) => {
    const answer = await whole(address, ...rest);
    if (!String(address).endsWith('/api/v1/galaxies')) return answer;
    return json((await answer.json()).map((galaxy) => ({ ...galaxy, link_by_website: true })), 200);
  };
});
await until('offering both ways', () => galaxies() && lowlight()?.textContent.includes('website'));
for (const way of ['Link in game with a code', 'Link on the galaxy’s website']) {
  assert.ok(lowlight().querySelectorAll('button').some((one) => one.textContent === `${way} of Lowlight`), way);
}

// The operator takes the galaxy out of the configuration. What is linked can still be unlinked.
await visit('/passport', () => {
  const { fetch: whole } = globalThis;
  globalThis.fetch = (address, ...rest) => (String(address).endsWith('/api/v1/galaxies') ? json([], 200) : whole(address, ...rest));
});
const leftover = () => galaxies()?.querySelectorAll('.galaxy-row').find((row) => row.textContent.includes('lowlight'));
await until('listing the galaxy that is gone', () => leftover());
await says('No characters can be linked here now.');
await press('Unlink lowlight', leftover);
await press('Unlink all its characters', leftover);
await says('lowlight is unlinked.');

// ------------------------------------------------------------------ A passkey

const { privateKey, publicKey } = generateKeyPairSync('ed25519');
const credentialId = randomBytes(16);
let userHandle = null;
const encode = (bytes) => Buffer.from(bytes).toString('base64url');
const clientData = (type, challenge) =>
  Buffer.from(JSON.stringify({ type, challenge: encode(challenge), origin: base, crossOrigin: false }));
const header = (site, flags) =>
  Buffer.concat([createHash('sha256').update(site).digest(), Buffer.from([flags, 0, 0, 0, 0])]);
Object.defineProperty(navigator, 'credentials', {
  value: {
    async create({ publicKey: asked }) {
      userHandle = asked.user.id;
      assert.equal(asked.authenticatorSelection.userVerification, 'required');
      const key = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32);
      const data = Buffer.concat([
        header(asked.rp.id, 0x45), Buffer.alloc(16), Buffer.from([0, credentialId.length]), credentialId,
        Buffer.from([0xa4, 1, 1, 3, 0x27, 0x20, 6, 0x21, 0x58, 32]), key,
      ]);
      return {
        id: encode(credentialId),
        response: { clientDataJSON: clientData('webauthn.create', asked.challenge), getAuthenticatorData: () => data },
      };
    },
    async get({ publicKey: asked }) {
      const data = header(asked.rpId, 5);
      const client = clientData('webauthn.get', asked.challenge);
      const signed = Buffer.concat([data, createHash('sha256').update(client).digest()]);
      return {
        id: encode(credentialId),
        response: { clientDataJSON: client, authenticatorData: data, signature: sign(null, signed, privateKey), userHandle },
      };
    },
  },
});

await visit('/passport');
await press('Add a passkey');
await leftFor('/passport?sign_in=attached');
await visit('/passport?sign_in=attached');
await says('You can sign in this way from now on.');
assert.equal(location.search, '');

// One of the two can go, and then the other is the only one and stays.
const methods = () => document.getElementById('sign-in');
const mail = () => methods().querySelectorAll('.tool-row').find((row) => row.textContent.startsWith('Email'));
await until('listing the methods', () => mail());
await press('Remove', mail);
await press('Remove it and sign out elsewhere', mail);
await says('This is your only way in.');
assert.equal(methods().querySelectorAll('.tool-row').length, 1);
assert.ok(!methods().querySelectorAll('button').some((one) => one.textContent.startsWith('Remove')));

await fetch('/api/v1/session', { method: 'DELETE' });
await visit('/passport');
await press('Use a passkey');
await until('signing in', () => cookies().includes('sg_session='));
await visit('/passport');
await says('How you sign in');

// ------------------------------------------------------------------ What went wrong

await visit('/passport?sign_in=method_in_use');
await says('This belongs to another account here');
await visit('/passport?sign_in=new');
await says('How you sign in');
nothingBroke();
process.exit(0);

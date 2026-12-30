// The owner's Passport: what is hidden, what others see, and the tools to change either.

import { get, patch, post, put, remove, segment } from './api.js';
import { fill, h } from './dom.js';
import { colour, galaxyName } from './galaxies.js';
import { comingBack, linksTool } from './passport-links.js';
import { datapad, historyRow } from './passport-view.js';
import { inboxLine, inboxSeen } from './shell.js';
import { ways } from './sign-in-methods.js';
import { galaxyOf, nameFrom } from './tags.js';
import { exactly } from './time.js';
import { button, checks, field, form, input, load, once, outcome, twice } from './ui.js';

export function ownerPage(region, start, map, tags, arrival) {
  let owner = start;
  let asOthers = false;
  let asked = 0;
  let latest = 0;
  const pad = h('div');
  const said = outcome();
  const publishing = h('div');
  const galaxyTool = linksTool(map, { owner: () => owner, renew, said });
  const recorded = h('section', { class: 'tool' });
  const finding = h('div', { class: 'stack' });
  const interests = h('div');
  const kept = outcome();

  /**
   * Draws an answer with everything that depends on it, unless one that was asked for later is there
   * already. Whether it did.
   */
  function show(mine, read) {
    if (mine < latest) return false;
    latest = mine;
    owner = read;
    draw();
    return true;
  }

  /** Reads the Passport again after a change. */
  async function renew() {
    const mine = (asked += 1);
    return show(mine, await get('/api/v1/me/passport'));
  }

  async function edit(changes) {
    const mine = (asked += 1);
    const saved = await patch('/api/v1/me/passport', changes);
    // Without a fresh answer, the page still has to say what was saved, such as who can see it.
    await renew().catch(() => show(mine, saved));
  }

  // -------------------------------------------------------- The datapad

  function characterRow({ character, public: shown }) {
    const { shell_id: id, galaxy_id: galaxy, name, title } = character;
    const about = [galaxyName(map, galaxy), title].filter(Boolean).join(' · ');
    const control = h('button', {
      class: 'switch',
      type: 'button',
      role: 'switch',
      'aria-checked': String(shown),
      'aria-label': `Show ${name} of ${galaxyName(map, galaxy)}`,
      'data-shell': id,
    }, h('i'), shown ? 'Shown' : 'Hidden');
    control.addEventListener('click', () => once(control, said, async () => {
      await put(`/api/v1/me/characters/${segment(id)}/visibility`, { public: !shown });
      await renew();
      pad.querySelector(`[data-shell="${CSS.escape(id)}"]`)?.focus({ preventScroll: true });
      said.good(shown ? `${name} is hidden. Only you see them.` : `${name} is on your Passport${owner.published ? ' for everyone to see' : ''}.`);
    }));
    const unlink = twice(['Unlink', h('span', { class: 'sr' }, ` ${name}`)], `Unlink ${name}`, said, async () => {
      await remove(`/api/v1/me/characters/${segment(id)}`);
      await renew();
      said.good(`${name} is unlinked. Link them again, and they come back as they were.`);
      pad.querySelector('.views [aria-pressed="true"]')?.focus({ preventScroll: true });
    });
    const row = h('li', { class: shown ? null : 'is-hidden' },
      h('div', {}, h('b', {}, name), h('span', {}, about),
        !shown && h('span', { class: 'secret' }, 'Hidden. Only you see it.'), unlink),
      control);
    return colour(row, map, galaxy);
  }

  function history() {
    const passport = owner.as_others_see_it;
    const attested = owner.characters.flatMap(({ character, public: shown, history: entries }) =>
      entries.map((entry) => historyRow(entry, passport, map,
        !shown && h('span', { class: 'unseen' }, `Hidden together with ${character.name}.`))));
    const rest = passport.history.filter((entry) => entry.provenance.kind !== 'origin');
    return [...attested, ...rest.map((entry) => historyRow(entry, passport, map,
      entry.provenance.kind === 'self_authored' && button('text-btn', ['Remove', h('span', { class: 'sr' }, `: ${entry.title}`)], said, async () => {
        await remove(`/api/v1/me/history/${segment(entry.entry_id)}`);
        await renew();
        said.good('Removed.');
        pad.querySelector('.views [aria-pressed="true"]')?.focus({ preventScroll: true });
      })))];
  }

  function drawPad() {
    const view = (words, others) =>
      h('button', {
        class: 'chip',
        type: 'button',
        'aria-pressed': String(asOthers === others),
        on: {
          click: () => {
            asOthers = others;
            said.clear();
            drawPad();
            pad.querySelector('.views [aria-pressed="true"]').focus({ preventScroll: true });
          },
        },
      }, words);
    const passport = owner.as_others_see_it;
    fill(pad,
      h('div', { class: 'views', role: 'group', 'aria-label': 'Whose view' },
        view('Your view', false), view('As others see it', true)),
      asOthers && !owner.published && h('p', { class: 'note others' }, 'Nobody sees this yet. It is how your Passport looks once you publish it.'),
      asOthers
        ? datapad(passport, map)
        : datapad(passport, map, { characters: owner.characters.map(characterRow), history: history() }));
  }

  // ------------------------------------------------------------- Tools

  function drawPublishing() {
    const result = outcome();
    const { handle } = owner.as_others_see_it;
    const set = (published) => async () => {
      await edit({ published });
      publishing.querySelector('button')?.focus();
    };
    fill(publishing, owner.published
      ? h('section', { class: 'tool' },
          h('h2', {}, 'Your Passport is public'),
          h('p', {}, 'Anyone with the address can see it: ', h('a', { href: `/passport/${segment(handle)}` }, `${location.host}/passport/${handle}`)),
          h('div', { class: 'actions' }, button('text-btn', 'Take it down', result, set(false))),
          result.element)
      : h('section', { class: 'banner' },
          h('h2', {}, 'Only you can see this Passport'),
          h('p', {}, 'Publish it when it says what you want it to. Hidden characters stay hidden.'),
          h('div', { class: 'actions' }, button('btn', 'Publish my Passport', result, set(true))),
          result.element));
  }

  function drawRecorded() {
    const result = outcome();
    const control = h('button', {
      class: 'switch', type: 'button', role: 'switch',
      'aria-checked': String(owner.show_hosted), 'aria-label': 'Show the nights I hosted',
    }, h('i'), owner.show_hosted ? 'Shown' : 'Hidden');
    control.addEventListener('click', () => once(control, result, async () => {
      await edit({ show_hosted: !owner.show_hosted });
      recorded.querySelector('button').focus({ preventScroll: true });
    }));
    fill(recorded, h('h2', {}, 'Nights you hosted'),
      h('p', {}, 'The network counts a date you set once you are in the room with somebody else. It knows you by the characters you show, so come with one of those.'),
      h('div', {}, control), result.element);
  }

  /** Whether others find this Passport, and what still stands in the way of it. */
  function drawFinding() {
    const result = outcome();
    const { discoverable: on, published } = owner;
    const control = h('button', {
      class: 'switch', type: 'button', role: 'switch',
      'aria-checked': String(on), 'aria-label': 'Let others find me',
    }, h('i'), on ? 'On' : 'Off');
    control.addEventListener('click', () => once(control, result, async () => {
      await edit({ discoverable: !on });
      finding.querySelector('button').focus({ preventScroll: true });
    }));
    const shows = owner.characters.some((one) => one.public);
    const people = h('a', { href: '/communities?kind=people' }, 'the list of people');
    let state = ['You are not on ', people, '.'];
    if (on && !published) state = ['You are not on ', people, ' yet, because your Passport is not public.'];
    else if (on && !shows) state = ['You are not on ', people, ' yet. Show a character first.'];
    else if (on) state = ['You are on ', people, ', with the characters you show.'];
    fill(finding,
      h('p', {}, 'Others can find your Passport by your interests and by the galaxies of the characters you show. A hidden character never counts, and you are not found anywhere for it.'),
      h('div', {}, control), h('p', { class: 'note' }, state), result.element);
  }

  let drawn = '';
  /** The form is only built again if what it offers has changed, so that no typing is lost. */
  function drawInterests() {
    const linked = [...new Set(owner.links.map((link) => link.galaxy_id))];
    const now = JSON.stringify([linked, owner.interests]);
    if (now === drawn) return;
    drawn = now;
    const chosen = owner.interests.map((tag) => tag.id);
    const network = checks('Interests, up to five', 'interests', tags.map(({ id, label }) => [id, label]), chosen);
    const own = linked.map((id) => {
      const labels = owner.interests.filter((tag) => galaxyOf(tag.id) === id).map((tag) => tag.label);
      const control = input(`own-${id}`, { value: labels.join(', '), maxlength: '170', placeholder: 'Harbor days' });
      const names = () => control.value.split(',').map(nameFrom).filter(Boolean);
      return { element: field(`Only on ${galaxyName(map, id)}`, control), values: () => names().map((name) => `${id}/${name}`) };
    });
    const hint = own.length
      ? 'Put commas between a galaxy’s own interests. Others see them only while you show a character from there.'
      : 'Link a galaxy to add interests that only it has.';
    fill(interests, form(
      [network.element, own.map((one) => one.element), h('p', { class: 'note' }, hint)],
      'Save my interests',
      async () => {
        kept.clear();
        const wanted = [...network.values(), ...own.flatMap((one) => one.values())];
        await edit({ interests: wanted });
        interests.querySelector('[type="submit"]')?.focus({ preventScroll: true });
        kept.good('Saved.');
      },
    ));
  }

  function editTool() {
    const passport = owner.as_others_see_it;
    return h('details', { class: 'tool' }, h('summary', {}, 'Edit your profile'), form(
      [
        field('Name', input('display_name', { required: true, maxlength: '40', value: passport.display_name })),
        field('Role', input('role', { maxlength: '40', value: passport.role, placeholder: 'Entertainer' })),
        field('Tagline', input('tagline', { maxlength: '120', value: passport.tagline })),
        field('Plays as', input('plays_as', { value: passport.plays_as.join(', ') }), 'Up to six, with commas between them.'),
        field('Around', input('around', { maxlength: '80', value: passport.around, placeholder: 'Saturday and Sunday evenings' })),
      ],
      'Save',
      async (values, result) => {
        const plays = values.plays_as.split(',').map((one) => one.trim()).filter(Boolean);
        await edit({ ...values, plays_as: plays });
        result.good('Saved.');
      },
    ));
  }

  const wordsTool = () =>
    h('details', { class: 'tool' }, h('summary', {}, 'Add something in your own words'), form(
      [
        field('What', input('title', { required: true, maxlength: '80' }), 'It is marked as said by you, not verified.'),
        field('When', input('when', { maxlength: '10', placeholder: '2025', pattern: '[0-9]{4}(-[0-9]{2}(-[0-9]{2})?)?' }), 'Optional: 2025, 2025-06 or 2025-06-14.'),
      ],
      'Add to my history',
      async (values, result, element) => {
        await post('/api/v1/me/history', values);
        element.reset();
        await renew();
        result.good('Added.');
      },
    ));

  function inboxTool() {
    const place = h('div', { class: 'region' });
    load(place, () => get('/api/v1/me/inbox'), (items) => {
      inboxSeen(items);
      fill(place, items.length
        ? h('ul', { class: 'stack' }, items.map((item) => h('li', { class: 'tool-row' }, h('div', {}, inboxLine(item)))))
        : h('p', { class: 'note' }, 'Replies to your notices and what you asked to be told about arrive here.'));
    });
    return h('section', { class: 'tool', id: 'inbox' }, h('h2', {}, 'Inbox'), place);
  }

  /** Every way into this account. The last one that works stays. */
  function methodsTool() {
    const path = '/api/v1/me/sign-in-methods';
    const place = h('div', { class: 'region' });
    const { handle } = owner.as_others_see_it;
    const look = () => load(place, () => Promise.all([get(path), get('/api/v1/sign-in')]), ([own, offered]) => {
      const result = outcome();
      const working = own.filter((one) => one.works);
      const row = (one) => h('div', { class: 'tool-row' },
        h('div', {}, h('b', {}, one.provider), one.label && ` ${one.label}`,
          h('small', {}, one.works ? `Added ${exactly(one.created_at_unix)}. Last used ${exactly(one.last_used_at_unix)}.` : 'It lets nobody in at the moment.')),
        one.removable && twice(['Remove', h('span', { class: 'sr' }, ` ${one.provider} ${one.label}`)], 'Remove it and sign out elsewhere', result, async () => {
          await remove(`${path}/${segment(one.identity_id)}`);
          await look();
        }));
      let warning = null;
      if (working.length === 0) warning = 'None of your ways in works now. Add one before you sign out.';
      else if (working.every((one) => one.kind === 'origin')) warning = 'If your galaxy goes away, nothing lets you in here. Add another way that is not a galaxy.';
      else if (working.length === 1) warning = 'This is your only way in. Add a second one, so that losing it does not lock you out.';
      fill(place, h('div', { class: 'stack' },
        own.map(row),
        warning && h('p', { class: 'warning' }, warning),
        result.element,
        h('details', { open: working.length < 2 }, h('summary', {}, 'Add a way to sign in'),
          h('div', { class: 'stack' }, ways(offered, path, handle)))));
    });
    look();
    return h('section', { class: 'tool', id: 'sign-in' }, h('h2', {}, 'How you sign in'), place);
  }

  function accountTool() {
    const result = outcome();
    return h('details', { class: 'tool' }, h('summary', {}, 'Your account'), h('div', { class: 'stack' },
      h('p', {}, h('a', { href: '/api/v1/me/export', download: 'shared-galaxies-passport.json' }, 'Export everything'),
        '. The signed records in it can be checked without this site.'),
      h('div', { class: 'actions' }, button('act', 'Sign out', result, async () => {
        await remove('/api/v1/session');
        location.assign('/passport');
      })),
      h('div', {}, twice('Delete my account', 'Delete it all for good', result, async () => {
        await remove('/api/v1/me');
        location.assign('/passport');
      })),
      result.element));
  }

  function draw() {
    drawPad();
    drawPublishing();
    galaxyTool.draw();
    drawRecorded();
    drawFinding();
    drawInterests();
  }

  draw();
  const back = comingBack(start, map);
  fill(region,
    arrival ?? (back && banner(...back)),
    h('div', { class: 'passport' },
      h('div', { class: 'stack' }, pad, said.element),
      h('div', { class: 'passport-tools' },
        publishing, galaxyTool.element, methodsTool(),
        h('section', { class: 'tool' }, h('h2', {}, 'Find each other'), finding, interests, kept.element),
        editTool(), wordsTool(), inboxTool(), recorded, accountTool())));
}

export const banner = (title, words, ...actions) =>
  h('section', { class: 'banner', role: 'status' }, h('h2', {}, title), h('p', {}, words), actions);

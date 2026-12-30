// One community: who is in it, how to join or answer, and its owner's tools.

import { get, getPage, here, patch, post, put, remove, segment } from './api.js';
import { fill, h } from './dom.js';
import { galaxies, galaxyName, pennant } from './galaxies.js';
import { calendarOf, invitation, KINDS, nextSession, roster } from './listing.js';
import { follows, maybeSession, reminders, signInLink, tellMe, toggle } from './shell.js';
import { exactly, today, weekly } from './time.js';
import { button, check, checks, count, empty, field, form, input, load, newId, once, outcome, select, twice } from './ui.js';

const region = document.getElementById('community');
const slug = here();
const path = `/api/v1/communities/${segment(slug)}`;

let map = new Map();
let tags = [];
let owner = null;
/** How the owner takes part in this community, if they do. */
let membership;

const mine = (listing) => owner?.as_others_see_it.handle === listing.posted_by.handle;

// --------------------------------------------------------------- Facts

function facts(listing) {
  const { detail, posted_by: person } = listing;
  const fact = (name, ...value) => h('div', {}, h('dt', {}, name), h('dd', {}, ...value));
  const list = [];
  if (detail.kind === 'guild') {
    list.push(fact('Chapters', detail.chapters.length
      ? h('ul', {}, detail.chapters.map((chapter) =>
          h('li', {}, pennant(map, chapter.galaxy_id), ` ${chapter.name}, ${count(chapter.members, 'member', 'members')}`)))
      : 'None confirmed yet'));
  }
  if (detail.kind === 'discord') {
    if (detail.members !== null) list.push(fact('Members', `${detail.members.toLocaleString('en')}, as listed`));
    if (detail.galaxies.length) {
      list.push(fact('Listed for', h('ul', {}, detail.galaxies.map((id) => h('li', {}, pennant(map, id))))));
    }
    list.push(fact('Confirmed by', detail.confirmed_by.length
      ? h('ul', {}, detail.confirmed_by.map((id) => h('li', {}, pennant(map, id))))
      : 'No galaxy yet. Only its lister vouches for this link.'));
  }
  if (detail.kind === 'playgroup' || detail.kind === 'looking_for') {
    list.push(fact('Galaxies', detail.galaxies.length
      ? h('ul', {}, detail.galaxies.map((id) => h('li', {}, pennant(map, id))))
      : 'Any'));
  }
  if (detail.kind === 'playgroup') {
    if (detail.cadence) list.push(fact('Meets', detail.cadence));
    const next = nextSession(listing);
    list.push(fact('Next session', next ? exactly(next) : 'No date set'));
  }
  if (detail.kind === 'looking_for') list.push(fact('Comes down', exactly(detail.expires_at_unix)));
  const words = detail.kind === 'looking_for' ? 'Posted by' : 'Listed by';
  // A Passport may not be published, so this is a name and not a promise of a page.
  list.push(fact(words, `${person.name} (${person.handle})`));
  return h('dl', { class: 'facts' }, list);
}

function sheet(listing) {
  const said = outcome();
  const panel = h('div', { class: 'more', id: newId(), hidden: true });
  const target = { kind: 'community', id: listing.slug };
  const actions = [];
  if (listing.detail.kind === 'discord') {
    const link = invitation(listing);
    if (link.tagName === 'A') link.className = 'act go';
    actions.push(link);
  }
  if (listing.detail.kind === 'playgroup') {
    actions.push(tellMe(owner, target, listing.name, calendarOf(listing), panel, said));
  }
  if (owner) {
    actions.push(toggle(follows, target, 'act', (on) => (on ? 'Following' : 'Follow'), said, (on) =>
      said.good(on ? 'Its news is in your Holonet feed.' : 'Its news is out of your Holonet feed.')));
  }
  return h('section', { class: 'swin shadow' },
    h('div', { class: 'swin-bar' }, h('span', { class: 'swin-title' }, KINDS[listing.detail.kind]), h('span', { class: 'grip' })),
    h('div', { class: 'swin-list sheet' },
      h('h1', { id: 'name' }, listing.name),
      h('p', { class: 'lede' }, listing.blurb),
      listing.tags.length > 0 && h('ul', { class: 'chips', 'aria-label': 'Interests' }, listing.tags.map((tag) =>
        h('li', {}, h('a', { class: 'chip', href: `/communities?tag=${segment(tag.id)}` }, tag.label)))),
      facts(listing),
      h('div', { class: 'actions' }, actions),
      panel,
      said.element,
      listing.detail.kind === 'guild' && rosterOf(listing),
    ),
  );
}

function rosterOf(listing) {
  const place = h('div', { class: 'region' });
  const line = (entry) => {
    const mark = pennant(map, entry.character.galaxy_id);
    return h('li', {},
      h('span', {}, h('a', { href: `/passport/${segment(entry.person.handle)}` }, entry.person.name), ` as ${entry.character.name}`),
      mark);
  };
  const ask = (before) => getPage(before ? `${path}/roster?before=${segment(before)}` : `${path}/roster`);
  load(place, () => ask(), ({ items, next }) => {
    if (!items.length) {
      fill(place, h('p', { class: 'note' }, 'Nobody has put themselves on the roster yet.'));
      return;
    }
    const list = h('ul', { class: 'roster' }, items.map(line));
    const said = outcome();
    const older = h('button', { class: 'act', type: 'button' }, 'More of the roster');
    let cursor = next;
    older.hidden = !cursor;
    older.addEventListener('click', () => once(older, said, async () => {
      const page = await ask(cursor);
      list.append(...page.items.map(line));
      cursor = page.next;
      older.hidden = !cursor;
    }));
    fill(place, list, older, said.element);
  }, 'Reading the roster');
  return h('div', { class: 'stack' }, h('h2', { class: 'sub-h' }, roster(listing)), place);
}

// --------------------------------------------------------------- Tools

const tool = (title, ...children) => h('section', { class: 'tool' }, h('h2', {}, title), ...children);

function replyTool(listing) {
  if (!owner) return tool('Reply', h('p', {}, signInLink('Sign in'), ` to answer ${listing.posted_by.name}.`));
  return tool('Reply', form(
    [field(`To ${listing.posted_by.name}`, input('message', { required: true, maxlength: '500' }),
      `They see your handle, ${owner.as_others_see_it.handle}, and this one note. Say how to reach you.`)],
    'Send',
    async ({ message }, said, element) => {
      await post(`${path}/replies`, { message });
      element.reset();
      said.good('Sent to their inbox.');
    },
  ));
}

/** Being on the roster, and naming this community on one's Passport. */
function membershipTool(listing) {
  const guild = listing.detail.kind === 'guild';
  if (!owner) return tool(guild ? 'Are you a member?' : 'Are you in it?', h('p', {}, signInLink('Sign in'), ' to show it on your Passport.'));
  const chapters = new Set((listing.detail.chapters ?? []).map((chapter) => chapter.galaxy_id));
  const own = owner.characters.filter(({ character }) => chapters.has(character.galaxy_id));
  const said = outcome();
  const passport = check('Show it on my Passport', { name: 'on_passport', checked: Boolean(membership?.on_passport) });
  const onRoster = check('Put me on the roster', {
    name: 'on_roster',
    checked: Boolean(membership?.on_roster),
    disabled: !own.length,
  });
  const named = membership ? membership.shell_id : own[0]?.character.shell_id;
  const character = select('shell_id', [
    ['', 'Without a character'],
    ...own.map(({ character: one }) => [one.shell_id, `${one.name}, ${galaxyName(map, one.galaxy_id)}`]),
  ], named ?? '');
  const parts = guild
    ? [
        own.length
          ? field('Which character?', character, 'Their galaxy has to have named them a member. A hidden character stays off the roster until you show it.')
          : h('p', {}, 'Link a character from one of its galaxies on ', h('a', { href: '/passport' }, 'your Passport'), ' to join the roster.'),
        onRoster.element,
      ]
    : [];
  const save = form([...parts, passport.element], 'Save', async (_, result) => {
    const wanted = {
      shell_id: guild ? character.value || null : null,
      on_roster: onRoster.box.checked,
      on_passport: passport.box.checked,
    };
    await put(`/api/v1/me/memberships/${segment(listing.slug)}`, wanted);
    membership = wanted;
    result.good('Saved. ', h('a', { href: '/passport' }, 'See your Passport'));
  });
  const leave = button('text-btn', 'Take me off entirely', said, async () => {
    try {
      await remove(`/api/v1/me/memberships/${segment(listing.slug)}`);
    } catch (error) {
      if (error.status !== 404) throw error;
    }
    membership = undefined;
    onRoster.box.checked = false;
    passport.box.checked = false;
    said.good('You are not shown as part of it.');
  });
  return tool(guild ? 'Are you a member?' : 'Are you in it?', save, leave, said.element);
}

function ownerTools(listing) {
  const { detail } = listing;
  const said = outcome();
  const tools = [];
  if (detail.kind === 'guild') {
    const taken = new Set(detail.chapters.map((chapter) => chapter.galaxy_id));
    const free = [...map.values()].filter((galaxy) => !taken.has(galaxy.galaxy_id));
    if (free.length) {
      tools.push(tool('Add a chapter',
        h('p', {}, 'The galaxy confirms it before anyone else sees it.'),
        form(
          [
            field('Galaxy', select('galaxy_id', free.map((galaxy) => [galaxy.galaxy_id, galaxy.name]))),
            field('The guild’s name there', input('name', { maxlength: '80', value: listing.name })),
          ],
          'Ask the galaxy',
          async ({ galaxy_id: id, name }, result) => {
            await post(`${path}/chapters`, { galaxy_id: id, name: name || null });
            result.good(`Asked. It appears here once ${galaxyName(map, id)} confirms it.`);
          },
        )));
    }
    if (detail.chapters.length) {
      tools.push(tool('Guild news', form(
        [
          field('For galaxy', select('galaxy_id', detail.chapters.map(({ galaxy_id: id }) => [id, galaxyName(map, id)]))),
          field('Headline', input('headline', { required: true, maxlength: '120' })),
          field('Summary', h('textarea', { name: 'summary', maxlength: '280', rows: '3' })),
          field('Link', input('link', { type: 'url', placeholder: 'https://…' }), 'Optional.'),
        ],
        'Publish on the Holonet',
        async (values, result, element) => {
          await post(`${path}/stories`, {
            galaxy_id: values.galaxy_id,
            headline: values.headline,
            summary: values.summary.replace(/\s+/g, ' '),
            link: values.link || null,
            tags: listing.tags.map((tag) => tag.id),
          });
          element.reset();
          result.good('Published. ', h('a', { href: `/holonet?community=${segment(slug)}` }, 'See its news'));
        },
      )));
    }
  }
  tools.push(editTool(listing));
  tools.push(tool('Take it down',
    h('p', {}, 'This removes the listing with its roster, chapters and news.'),
    twice('Remove this listing', 'Remove it for good', said, async () => {
      await remove(path);
      location.assign('/communities');
    }),
    said.element));
  return tools;
}

function editTool(listing) {
  const { detail } = listing;
  const known = new Set(tags.map((tag) => tag.id));
  const own = listing.tags.filter((tag) => !known.has(tag.id));
  const interests = checks('Interests, up to five', 'tags', [...tags, ...own].map(({ id, label }) => [id, label]), listing.tags.map((tag) => tag.id));
  const on = detail.galaxies && checks('Galaxies', 'galaxies', [...map.values()].map((galaxy) => [galaxy.galaxy_id, galaxy.name]), detail.galaxies);
  const parts = [
    field('Name', input('name', { required: true, maxlength: '80', value: listing.name })),
    field('In a line or two', input('blurb', { maxlength: '280', value: listing.blurb })),
    interests.element,
    detail.kind === 'discord' && [
      field('Invite link', input('invite_url', { type: 'url', required: true, value: detail.invite_url })),
      field('Members', input('members', { type: 'number', min: '0', value: detail.members ?? '' })),
    ],
    on?.element,
    detail.kind === 'playgroup' && [
      field('How often', input('cadence', { maxlength: '80', value: detail.cadence })),
      h('div', { class: 'fields' },
        field('New first date', input('date', { type: 'date', min: today() })),
        field('Starts', input('time', { type: 'time', value: '19:00' })),
        field('Repeats', select('weeks', [['1', 'Just once'], ['4', '4 weeks'], ['8', '8 weeks'], ['12', '12 weeks']], '12'))),
      h('p', { class: 'note' }, 'New dates replace the old ones. Leave the date empty to keep them.'),
    ],
  ];
  return tool('Edit the listing', form(parts, 'Save', async (values) => {
    const edit = { name: values.name, blurb: values.blurb, tags: interests.values() };
    if (detail.kind === 'discord') {
      edit.invite_url = values.invite_url;
      edit.members = values.members ? Number(values.members) : null;
    }
    if (on) edit.galaxies = on.values();
    if (detail.kind === 'playgroup') {
      edit.cadence = values.cadence;
      if (values.date && values.time) edit.next_sessions = weekly(values.date, values.time, Number(values.weeks));
    }
    show(await patch(path, edit));
    document.getElementById('main').focus();
  }));
}

function show(listing) {
  document.title = `${listing.name} · Shared Galaxies`;
  const tools = [];
  if (listing.detail.kind === 'looking_for') {
    if (!mine(listing)) tools.push(replyTool(listing));
  } else {
    tools.push(membershipTool(listing));
  }
  if (mine(listing)) tools.push(...ownerTools(listing));
  fill(region, h('div', { class: 'community' }, sheet(listing), h('div', { class: 'passport-tools' }, tools)));
}

load(region, async () => {
  [map, tags, owner] = await Promise.all([galaxies(), get('/api/v1/tags'), maybeSession()]);
  if (owner) {
    // Only the export says it all: a membership through a hidden character shows nowhere else.
    const [{ directory }] = await Promise.all([get('/api/v1/me/export'), follows.load(), reminders.load()]);
    membership = directory.memberships.find((one) => one.slug === slug);
  }
  return get(path).catch((error) => {
    if (error.status === 404) return null;
    throw error;
  });
}, (listing) => {
  if (listing) show(listing);
  else {
    fill(region, empty('Not listed', 'No community has this address. A notice comes down after 30 days.',
      h('a', { class: 'act', href: '/communities' }, 'See the directory')));
  }
});

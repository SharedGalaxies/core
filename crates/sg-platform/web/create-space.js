// Making a Shared Space, or changing one: what it is made of, who may enter, and which galaxies can.

import { address, get, post, put, segment } from './api.js';
import { fill, h, setText } from './dom.js';
import { galaxies, galaxyName, pennant } from './galaxies.js';
import { session, signInLink } from './shell.js';
import { canJoin, standing } from './standing.js';
import { button, check, count, empty, field, input, load, newId, once, outcome, select, values } from './ui.js';

/** How long someone has stopped choosing before the galaxies are asked about it. */
const PAUSE_MS = 250;

const region = document.getElementById('make');
const preview = document.getElementById('preview');
const verdict = document.getElementById('verdict');
const id = new URLSearchParams(location.search).get('space');

let map = new Map();

// ------------------------------------------------------------ Modules

/** The control for one option of a module, and what it is set to. */
function option(spec, chosen) {
  const value = chosen ?? spec.default;
  const label = spec.label;
  if (spec.kind === 'flag') {
    const { box, element } = check(label, { checked: value === true });
    return { element, value: () => box.checked };
  }
  if (spec.kind === 'choice') {
    const control = select(undefined, spec.choices.map((choice) => [choice, choice]), value);
    return { element: field(label, control), value: () => control.value };
  }
  if (spec.kind === 'number') {
    const control = input(undefined, { type: 'number', step: spec.step ?? 'any', min: spec.min, max: spec.max, value, required: true });
    return {
      element: field(label, control, `From ${spec.min} to ${spec.max}${spec.step ? `, in steps of ${spec.step}` : ''}.`),
      value: () => Number(control.value),
    };
  }
  const control = input(undefined, { maxlength: spec.max_chars, value });
  return { element: field(label, control), value: () => control.value.trim() };
}

/** Checkboxes for the modules. `picked()` has them in the order in which they were ticked. */
function modules(offers, chosen, changed) {
  const order = chosen.map((module) => module.id);
  const all = offers.map((offer) => {
    const before = chosen.find((module) => module.id === offer.id);
    const options = offer.options.map((spec) => [spec.key, option(spec, before?.options?.[spec.key])]);
    // What is disabled does not have to be filled in, so a module that is not picked is in nobody's way.
    const optional = check('Only for players whose galaxy can use it', { checked: (before ?? offer).optional === true });
    const panel = h('fieldset', { class: 'more', id: newId(), 'aria-label': offer.name, hidden: !before, disabled: !before }, options.map(([, control]) => control.element), optional.element,
      h('p', { class: 'note' }, 'If this is off, players whose galaxy cannot use it stay out or only watch.'));
    const { box, element } = check(offer.name, { value: offer.id, checked: Boolean(before) });
    box.addEventListener('change', () => {
      const at = order.indexOf(offer.id);
      if (at >= 0) order.splice(at, 1);
      if (box.checked) order.push(offer.id);
      panel.hidden = !box.checked;
      panel.disabled = !box.checked;
      changed();
    });
    return {
      id: offer.id,
      element: h('li', {}, element, offer.blurb && h('p', { class: 'note' }, offer.blurb), panel),
      optional: () => optional.box.checked,
      options: () => Object.fromEntries(options.map(([key, control]) => [key, control.value()])),
    };
  });
  return {
    element: h('ul', { class: 'picks' }, all.map((module) => module.element)),
    picked: () => order.flatMap((picked) => {
      const module = all.find((one) => one.id === picked);
      return module ? [{ id: module.id, optional: module.optional(), options: module.options() }] : [];
    }),
    missing: order.filter((picked) => !all.some((one) => one.id === picked)),
  };
}

// ------------------------------------------------------------ The preview

/**
 * Everything that visitors need, each with the module that brings it in, if it is not a pick itself. Then
 * what is there for some of them.
 */
function needs(requires, neededBy) {
  const { requirements = [], asset_packs: packs = [], optional = [] } = requires;
  const needed = [...requirements, ...packs].map((name) => {
    const by = (neededBy[name] ?? []).map((needer) => needer.replaceAll('`', ''))
      .filter((needer) => needer.includes('.server.script.'));
    return h('li', {}, by.length ? `${name}, for ${by.join(', ')}` : name);
  });
  return [...needed, ...optional.map((name) => h('li', {}, `${name}, only for those who have it`))];
}

function showPreview({ requires, galaxies: all, needed_by: neededBy }) {
  const able = all.filter(canJoin).length;
  setText(verdict, `${able} of ${count(all.length, 'galaxy', 'galaxies')} can join.`);
  const rows = all.map((galaxy) => {
    return h('tr', {},
      h('th', { scope: 'row' }, pennant(map, galaxy.galaxy_id)),
      h('td', { class: canJoin(galaxy) ? 'yes' : 'no' }, canJoin(galaxy) ? 'Can join' : 'Blocked'),
      h('td', {}, `${galaxyName(map, galaxy.galaxy_id)} ${standing(galaxy)}`),
    );
  });
  fill(preview,
    h('table', { class: 'matrix' },
      h('thead', {}, h('tr', {}, ['Galaxy', 'Status', 'Why'].map((words) => h('th', { scope: 'col' }, words)))),
      h('tbody', {}, rows)),
    h('h3', { class: 'sub-h' }, 'What it needs'),
    h('ul', { class: 'note' }, needs(requires, neededBy)),
    h('p', { class: 'note' }, 'Every galaxy decides for itself which rooms its players may enter. One that blocks this room now can still allow it.'),
  );
}

let asked = 0;
let pause;

/** Only the answer to what is chosen last is shown. */
function look(build) {
  clearTimeout(pause);
  pause = setTimeout(async () => {
    const mine = (asked += 1);
    try {
      const answer = await post('/api/v1/me/spaces/preview', { build: build(), space_id: id });
      if (mine === asked) showPreview(answer);
    } catch (error) {
      if (mine !== asked) return;
      if (!('status' in error)) throw error;
      setText(verdict, error.message);
      fill(preview);
    }
  }, PAUSE_MS);
}

// ------------------------------------------------------------ The form

function show({ offers, space, guilds }) {
  const known = space ?? { name: '', blurb: '', access: { kind: 'public' }, listed: true, build: { scene: '', modules: [] } };
  const open = ['starting', 'running', 'idle_sleeping'].includes(space?.state);
  const scenes = select('scene', offers.scenes.map((scene) => [scene.id, scene.name]), known.build.scene || offers.scenes[0].id);
  const about = h('p', { class: 'note' });
  const describe = () => {
    const scene = offers.scenes.find((one) => one.id === scenes.value);
    setText(about, `${scene?.blurb ?? ''} Room for ${scene?.max_visitors ?? 0}.`.trim());
  };
  const build = () => ({ scene: scenes.value, modules: picks.picked() });
  const changed = () => {
    describe();
    look(build);
  };
  const picks = modules(offers.modules, known.build.modules, changed);
  scenes.addEventListener('change', changed);

  const access = select('access', [
    ['public', 'Everyone whose galaxy can join'],
    ['link', 'Only people I send the link to'],
    ...guilds.map(({ slug, name }) => [`guild ${slug}`, `Members of ${name}`]),
  ], known.access.slug ? `guild ${known.access.slug}` : known.access.kind);
  const listed = check('Show it on the website', { checked: known.listed || known.access.kind === 'link' });
  const byLink = () => {
    listed.element.hidden = access.value === 'link';
  };
  access.addEventListener('change', byLink);

  const said = outcome();
  const form = h('form', { class: 'form', method: 'post' });
  const draft = (start) => {
    const { name, blurb } = values(form);
    const [kind, slug] = access.value.split(' ');
    return {
      name,
      blurb,
      build: build(),
      access: kind === 'guild' ? { kind: 'community', slug } : { kind },
      listed: kind !== 'link' && listed.box.checked,
      start,
    };
  };
  const save = async (start) => {
    if (space) await put(`/api/v1/me/spaces/${segment(id)}`, draft(start));
    else await post('/api/v1/me/spaces', draft(start));
    location.assign('/my-spaces');
  };
  const begin = space ? (open ? 'Save and start it again' : 'Save and start') : 'Create and start';
  const submit = h('button', { class: 'act go', type: 'submit' }, begin);
  form.addEventListener('submit', (event) => {
    event.preventDefault();
    once(submit, said, () => save(true));
  });
  const later = button('act', space ? 'Save only' : 'Keep as a draft', said, async () => {
    if (form.reportValidity()) await save(false);
  });
  fill(form,
    field('Name', input('name', { required: true, maxlength: 60, value: known.name })),
    field('What goes on there', input('blurb', { maxlength: 280, value: known.blurb }), 'One line, for the list and the terminals.'),
    field('Place', scenes),
    about,
    h('fieldset', {},
      h('legend', {}, 'Modules'),
      offers.modules.length ? picks.element : h('p', { class: 'note' }, 'There are none to pick yet.'),
      offers.modules.length > 1 && h('p', { class: 'note' }, 'If two of them want to decide the same thing, the one you ticked first does.'),
      picks.missing.length > 0 && h('p', { class: 'note' }, `No longer on offer, and left out when you save: ${picks.missing.join(', ')}.`),
    ),
    field('Who may enter', access, guilds.length ? null : 'If you list a guild under Communities, you can also open a room to its members only.'),
    listed.element,
    open && h('p', { class: 'note' }, 'It is open. A new name or way in counts at once. A new place or modules count when it starts again, and whoever is there then goes home.'),
    h('div', { class: 'actions' }, submit, later),
    said.element,
  );
  // Options are typed into.
  picks.element.addEventListener('input', () => look(build));
  fill(region, form);
  byLink();
  changed();
}

/** What the form starts with, or `null` for someone who is not signed in. */
async function ask() {
  const [owner, known] = await Promise.all([session(), galaxies()]);
  map = known;
  if (!owner) return null;
  const mine = await get('/api/v1/me/spaces');
  if (!mine.invited) return { mine };
  const space = id ? mine.spaces.find((one) => one.space_id === id) : null;
  if (id && (!space || space.state === 'taken_down')) return { mine, gone: true };
  const [offers, { directory }] = await Promise.all([get(address('/api/v1/me/spaces/offers', { space: id })), get('/api/v1/me/export')]);
  return { mine, offers, space, guilds: directory.listings.filter(({ detail }) => detail.kind === 'guild') };
}

if (id) setText(document.getElementById('title'), 'Change your room');
load(region, ask, (answer) => {
  const back = h('a', { class: 'act', href: '/my-spaces' }, 'My Spaces');
  if (!answer) fill(region, empty('Sign in first', 'A room belongs to your Passport.', signInLink('Sign in')));
  else if (!answer.mine.invited) fill(region, empty('By invitation', 'Only invited creators can make rooms for now.', back));
  else if (answer.gone) fill(region, empty('Nothing to change', 'You have no such room, or it was taken down.', back));
  else show(answer);
}, 'Looking what there is');

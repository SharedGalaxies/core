// What every page shares: who is signed in, what they follow, and what they asked to be told.

import { get, put, remove } from './api.js';
import { fill, h, setText } from './dom.js';
import { machine, now, when } from './time.js';
import { disclosure, once, remembered } from './ui.js';

const INBOX_EVERY_MS = 60_000;

let asked;

/** The owner's own view of their Passport, or `null` for someone who is not signed in. */
export function session() {
  asked ??= get('/api/v1/me/passport').catch((error) => {
    if (error.status === 401) return null;
    asked = undefined;
    throw error;
  });
  return asked;
}

/** Like `session()`, for pages that work just as well when nobody can say. */
export const maybeSession = () => session().catch(() => null);

export const signInLink = (words) => h('a', { href: '/passport' }, words);

/** A set of `{ kind, id }` that belongs to the player: their follows or their reminders. */
function targets(path) {
  const all = new Set();
  const key = ({ kind, id }) => `${kind} ${id}`;
  let loaded;
  return {
    load() {
      loaded ??= get(path).then(
        (list) => list.forEach((target) => all.add(key(target))),
        (error) => {
          loaded = undefined;
          throw error;
        },
      );
      return loaded;
    },
    has: (target) => all.has(key(target)),
    async set(target, on) {
      if (on) await put(path, target);
      else await remove(`${path}?${new URLSearchParams(target)}`);
      if (on) all.add(key(target));
      else all.delete(key(target));
    },
  };
}

export const follows = targets('/api/v1/me/follows');
export const reminders = targets('/api/v1/me/reminders');

/** A button that is pressed while `target` is in the set. `words(on)` labels it. */
export function toggle(set, target, className, words, said, after = () => {}) {
  const control = h('button', { class: className, type: 'button' });
  const show = () => {
    const on = set.has(target);
    control.setAttribute('aria-pressed', String(on));
    setText(control, words(on));
  };
  control.addEventListener('click', () =>
    once(control, said, async () => {
      await set.set(target, !set.has(target));
      show();
      await after(set.has(target));
    }),
  );
  show();
  return control;
}

/**
 * "Tell me next time" for a Shared Space or a community. Signed in, it is a switch. Otherwise it
 * opens `panel` with the ways to be told without an account of one's own yet.
 */
export function tellMe(owner, target, name, calendar, panel, said) {
  if (owner) {
    return toggle(reminders, target, 'act', (on) => (on ? 'We’ll tell you' : 'Tell me next time'), said, async (on) => {
      if (!on) {
        said.good('You won’t be told about this any more.');
        return;
      }
      const say = (allowed) => said.good(
        allowed
          ? 'You’ll be told here 15 minutes before it starts, while this site is open. '
          : 'It will be in your Passport’s inbox 15 minutes before it starts. ',
        calendarLink(calendar, name),
      );
      say(false);
      // The browser may leave its question open for as long as it likes, so nothing waits for it.
      mayNotify().then((allowed) => allowed && reminders.has(target) && say(true));
    });
  }
  return disclosure('act', 'Tell me next time', panel, () => [
    h('p', {}, signInLink('Sign in'), ' and we tell you 15 minutes before it starts.'),
    h('p', {}, 'Or keep the date yourself. ', calendarLink(calendar, name)),
  ]);
}

/** `calendar` is null while there is no date to put in one. */
const calendarLink = (calendar, name) =>
  calendar
    ? h('a', { href: calendar, download: '', 'aria-label': `Add ${name} to your calendar` }, 'Add it to your calendar')
    : 'No date is set yet.';

async function mayNotify() {
  if (!('Notification' in window)) return false;
  if (Notification.permission !== 'default') return Notification.permission === 'granted';
  try {
    return (await Notification.requestPermission()) === 'granted';
  } catch {
    return false;
  }
}

/** Something short that a person should see wherever they are on the page. */
export function notice(...words) {
  const element = h('div', { class: 'notice' }, h('div', {}, ...words));
  element.append(
    h('button', { class: 'text-btn', type: 'button', on: { click: () => element.remove() } }, 'Close'),
  );
  document.getElementById('notices').append(element);
}

export function inboxWords(item) {
  if (item.kind === 'reply') return `${item.from_handle} answered “${item.listing_name}”`;
  return `${item.name} starts ${when(item.starts_at_unix)}`;
}

const targetPage = ({ kind, id }) =>
  kind === 'space' ? `/spaces#space-${id}` : `/communities/${encodeURIComponent(id)}`;

/** One line of the inbox, linked to what it is about. */
export function inboxLine(item) {
  const href =
    item.kind === 'reply' ? `/communities/${encodeURIComponent(item.listing_slug)}` : targetPage(item.target);
  return [
    h('a', { href }, inboxWords(item)),
    item.kind === 'reply' && h('p', {}, item.message),
    h('small', {}, h('time', { datetime: machine(item.created_at_unix) }, when(item.created_at_unix))),
  ];
}

/** Marks everything up to now as seen in this browser. */
export function inboxSeen(items) {
  const newest = Math.max(0, ...items.map((item) => item.created_at_unix));
  if (newest > Number(remembered.get('inbox-seen'))) remembered.set('inbox-seen', String(newest));
  document.getElementById('inbox-count').hidden = true;
}

/** The inbox is where a due reminder arrives, so asking for it is what raises a notification. */
function watchInbox() {
  const told = new Set();
  const look = async () => {
    try {
      const items = await get('/api/v1/me/inbox');
      const seen = Number(remembered.get('inbox-seen'));
      const unseen = items.filter((item) => item.created_at_unix > seen);
      const badge = document.getElementById('inbox-count');
      badge.hidden = unseen.length === 0;
      if (unseen.length) {
        fill(badge, unseen.length, h('span', { class: 'sr' }, ' new in your inbox'));
      }
      for (const item of unseen) {
        // Replies wait. A reminder is worth saying while there is still time to go.
        const timely = item.kind === 'reminder' && item.starts_at_unix > now() - 3600;
        if (timely && !told.has(item.item_id)) raise(item);
        told.add(item.item_id);
      }
    } catch {
      // The page itself says when the Platform cannot be reached.
    }
  };
  const raise = (item) => {
    notice(h('a', { href: targetPage(item.target) }, inboxWords(item)));
    const known = remembered.get('last-notified') === item.item_id;
    if ('Notification' in window && Notification.permission === 'granted' && !known) {
      remembered.set('last-notified', item.item_id);
      try {
        new Notification(item.name, { body: inboxWords(item), tag: item.item_id });
      } catch {
        // Some browsers only allow this from a service worker. The notice on the page stays.
      }
    }
  };
  look();
  setInterval(look, INBOX_EVERY_MS);
}

maybeSession().then((owner) => {
  if (owner) watchInbox();
});

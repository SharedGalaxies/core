// The API speaks in exact times. People read them in their own time zone.

const HOUR = 3600;
const DAY = 24 * HOUR;

export const now = () => Math.floor(Date.now() / 1000);

const format = (options) => {
  const formatter = new Intl.DateTimeFormat('en-GB', options);
  return (unix) => formatter.format(new Date(unix * 1000));
};
const weekday = format({ weekday: 'short' });
const day = format({ day: 'numeric', month: 'short' });
const full = format({ dateStyle: 'full', timeStyle: 'short' });

/** "7 pm" or "7:30 pm". */
function clock(unix) {
  const date = new Date(unix * 1000);
  const minutes = date.getMinutes();
  const hour = date.getHours() % 12 || 12;
  const half = date.getHours() < 12 ? 'am' : 'pm';
  return minutes ? `${hour}:${String(minutes).padStart(2, '0')} ${half}` : `${hour} ${half}`;
}

/** "Thu 7 pm", or "12 Jan 7 pm" once the weekday alone would not say which week. */
export function when(unix) {
  const far = unix - now() >= 6 * DAY || unix < now() - HOUR;
  return `${far ? day(unix) : weekday(unix)} ${clock(unix)}`;
}

export const exactly = (unix) => full(unix);

/** "2h", as the Holonet dates its stories. */
export function ago(unix) {
  const seconds = now() - unix;
  if (seconds < 60) return 'now';
  if (seconds < HOUR) return `${Math.floor(seconds / 60)}m`;
  if (seconds < DAY) return `${Math.floor(seconds / HOUR)}h`;
  if (seconds < 14 * DAY) return `${Math.floor(seconds / DAY)}d`;
  return day(unix);
}

export const machine = (unix) => new Date(unix * 1000).toISOString();

/**
 * The same local time every week from a local date and time on. The browser does this because it
 * knows the host's time zone and when its clocks change.
 */
export function weekly(date, time, count) {
  const [year, month, dayOfMonth] = date.split('-').map(Number);
  const [hour, minute] = time.split(':').map(Number);
  return Array.from({ length: count }, (_, week) =>
    Math.floor(new Date(year, month - 1, dayOfMonth + 7 * week, hour, minute).getTime() / 1000),
  );
}

/** Today's date as an `<input type="date">` wants it. */
export function today() {
  const date = new Date();
  const two = (number) => String(number).padStart(2, '0');
  return `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())}`;
}

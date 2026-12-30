// The Platform's public API. The app uses nothing else, so the API can do all that the app can.

const TIMEOUT_MS = 20_000;

export class ApiError extends Error {
  constructor(status, code, message, details) {
    super(message);
    Object.assign(this, { status, code, details });
  }
}

async function request(method, path, body) {
  const headers = body === undefined ? {} : { 'content-type': 'application/json' };
  let response;
  let text;
  try {
    response = await fetch(path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(TIMEOUT_MS),
    });
    text = await response.text();
  } catch {
    throw new ApiError(0, 'unreachable', 'The network directory cannot be reached right now.');
  }
  let answer = null;
  try {
    answer = text ? JSON.parse(text) : null;
  } catch {
    // Not from the Platform, or cut off. The status says the rest.
  }
  if (!response.ok) {
    const { code = 'unknown', message, details } = answer?.error ?? {};
    throw new ApiError(response.status, code, message ?? 'That did not work. Try again in a moment.', details);
  }
  return { answer, response };
}

export const get = async (path) => (await request('GET', path)).answer;

/** One page of a list, with the address of the next one. */
export async function getPage(path) {
  const { answer, response } = await request('GET', path);
  return { items: answer, next: response.headers.get('sg-next-before') };
}

export const post = async (path, body) => (await request('POST', path, body)).answer;
export const put = async (path, body) => (await request('PUT', path, body)).answer;
export const patch = async (path, body) => (await request('PATCH', path, body)).answer;
export const remove = async (path, body) => (await request('DELETE', path, body)).answer;

/** `address('/api/v1/spaces', { galaxy: 'lowlight', tag: '' })` leaves out what is empty. */
export function address(path, query) {
  const search = new URLSearchParams(Object.entries(query).filter(([, value]) => value));
  return search.size ? `${path}?${search}` : path;
}

/** One segment of a path. */
export const segment = encodeURIComponent;

/** The handle or slug that this page's own address names, or an empty string. */
export function here() {
  const name = location.pathname.split('/')[2] ?? '';
  try {
    return decodeURIComponent(name);
  } catch {
    // Not a name anyone can have, so the Platform will say that nobody does.
    return name;
  }
}

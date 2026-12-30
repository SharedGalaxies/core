// Just enough of a browser to run a page of the web app in Node.js against a real Platform.

export class Node extends EventTarget {
  childNodes = [];
  parent = null;
  get children() {
    return this.childNodes.filter((node) => node instanceof Element);
  }
  get childElementCount() {
    return this.children.length;
  }
  get textContent() {
    return this.childNodes.map((node) => node.textContent).join('');
  }
  set textContent(text) {
    this.replaceChildren(text);
  }
  get isConnected() {
    return this === document.body || Boolean(this.parent?.isConnected);
  }
  contains(other) {
    return Boolean(other) && (other === this || this.contains(other.parent));
  }
  remove() {
    if (this.parent) this.parent.childNodes = this.parent.childNodes.filter((node) => node !== this);
    this.parent = null;
  }
  insertBefore(node, next) {
    const added = typeof node === 'string' ? new Text(node) : node;
    added.remove();
    const at = next ? this.childNodes.indexOf(next) : this.childNodes.length;
    this.childNodes.splice(at, 0, added);
    added.parent = this;
  }
  append(...nodes) {
    for (const node of nodes) this.insertBefore(node, null);
  }
  replaceChildren(...nodes) {
    for (const node of [...this.childNodes]) node.remove();
    this.append(...nodes);
  }
}

class Text extends Node {
  constructor(text) {
    super();
    this.data = text;
  }
  get textContent() {
    return this.data;
  }
}

class Element extends Node {
  attributes = new Map();
  dataset = new Proxy({}, { get: (_, name) => this.getAttribute(`data-${name}`) ?? undefined });
  style = { setProperty() {} };
  open = false;
  chosen = null;
  classList = {
    add() {},
    remove() {},
    toggle() {},
  };
  constructor(tag) {
    super();
    this.tag = tag;
  }
  setAttribute(name, value) {
    this.attributes.set(name, String(value));
  }
  getAttribute(name) {
    return this.attributes.get(name) ?? null;
  }
  hasAttribute(name) {
    return this.attributes.has(name);
  }
  removeAttribute(name) {
    this.attributes.delete(name);
  }
  get id() {
    return this.getAttribute('id') ?? '';
  }
  set id(id) {
    this.setAttribute('id', id);
  }
  get options() {
    return this.all((element) => element.tag === 'option');
  }
  get value() {
    const values = this.options.map((option) => option.getAttribute('value'));
    if (this.tag === 'select') return values.includes(this.chosen) ? this.chosen : (values[0] ?? '');
    return this.chosen ?? this.getAttribute('value') ?? '';
  }
  set value(value) {
    this.chosen = value;
  }
  /** Every element in this one that fits. */
  all(fits) {
    return this.children.flatMap((child) => [...(fits(child) ? [child] : []), ...child.all(fits)]);
  }
  get checked() {
    return this.ticked ?? this.hasAttribute('checked');
  }
  set checked(ticked) {
    this.ticked = ticked;
  }
  get hidden() {
    return this.hasAttribute('hidden');
  }
  set hidden(hidden) {
    if (hidden) this.setAttribute('hidden', '');
    else this.removeAttribute('hidden');
  }
  get name() {
    return this.getAttribute('name') ?? '';
  }
  /** The named controls of a form. */
  get elements() {
    const controls = this.all((element) => element.hasAttribute('name'));
    return Object.fromEntries(controls.map((control) => [control.name, control]));
  }
  /** Knows `tag`, `.class` and `[name="value"]`, and lists of them. */
  matches(selectors) {
    return selectors.split(', ').some((selector) => {
      const [, name, value] = /^\[([a-z-]+)="(.*)"\]$/.exec(selector) ?? [];
      if (name) return this.getAttribute(name) === value;
      const classes = (this.getAttribute('class') ?? '').split(' ');
      return selector.startsWith('.') ? classes.includes(selector.slice(1)) : this.tag === selector;
    });
  }
  closest(selector) {
    return this.matches(selector) ? this : (this.parent?.closest?.(selector) ?? null);
  }
  querySelectorAll(selector) {
    return this.all((element) => element.matches(selector));
  }
  querySelector(selector) {
    return this.querySelectorAll(selector)[0] ?? null;
  }
  /** What a person does, which the elements around this one hear of too. */
  act(type) {
    for (let at = this; at; at = at.parent) {
      const event = new Event(type, { cancelable: true });
      Object.defineProperty(event, 'target', { value: this });
      at.dispatchEvent(event);
    }
  }
  getBoundingClientRect() {
    return { top: 0, bottom: 0 };
  }
  get disabled() {
    return this.hasAttribute('disabled');
  }
  set disabled(disabled) {
    if (disabled) this.setAttribute('disabled', '');
    else this.removeAttribute('disabled');
  }
  /** Whether everything that has to be filled in is, apart from what is disabled. */
  reportValidity() {
    const counts = (element) => !element.closest('[disabled=""]');
    return this.all((element) => element.hasAttribute('required') && counts(element)).every((element) => element.value);
  }
  /** Sends a form as a person does, which its browser does not let them while something is missing. */
  submit() {
    const sent = this.reportValidity();
    if (sent) this.act('submit');
    return sent;
  }
  focus() {
    document.activeElement = this;
  }
}

const VOID = new Set(['input', 'br', 'hr', 'meta', 'link']);

/** The elements of a page that this repository wrote, so nothing here has to be forgiving. */
function parse(html) {
  const root = new Element('body');
  let at = root;
  for (const [, closing, tag, attributes, text] of html.matchAll(/<(\/?)([a-z0-9]+)([^>]*)>|([^<]+)/g)) {
    if (text) {
      if (text.trim()) at.append(text);
    } else if (closing) {
      at = at.parent;
    } else {
      const element = new Element(tag);
      for (const [, name, value] of attributes.matchAll(/([a-z-]+)(?:="([^"]*)")?/g)) {
        element.setAttribute(name, value ?? '');
      }
      at.append(element);
      if (!VOID.has(tag)) at = element;
    }
  }
  return root;
}

// The app reports what breaks in its own code here, and tells the player only that something did.
const broken = [];
console.error = (error) => broken.push(error);

const kept = new Map();
const jar = new Map();
const { fetch } = globalThis;

/** Keeps `name=value`, or forgets the name when there is no value. */
function keep(pair) {
  const [name, value] = pair.split('=');
  if (value) jar.set(name, value);
  else jar.delete(name);
}

/** What the browser sends as its `Cookie` header. */
export const cookies = () => [...jar].map((pair) => pair.join('=')).join('; ');

/** Opens `address` of the Platform at `base` with this markup, in place of any page before it. */
export function open(base, cookie, address, html) {
  for (const pair of cookie.split('; ')) keep(pair);
  const location = Object.assign(new URL(address, base), {
    assign(to) {
      this.href = new URL(to, this).href;
    },
  });
  const globals = {
    Node,
    window: Object.assign(new EventTarget(), { innerHeight: 800, scrollBy() {} }),
    location,
    history: {
      replaceState(state, title, to) {
        location.href = new URL(to, location).href;
      },
    },
    localStorage: { getItem: (name) => kept.get(name) ?? null, setItem: (name, value) => kept.set(name, value) },
    document: Object.assign(new EventTarget(), {
      body: parse(html),
      activeElement: null,
      visibilityState: 'visible',
      createElement: (tag) => new Element(tag),
      createElementNS: (_, tag) => new Element(tag),
      createTextNode: (text) => new Text(text),
      getElementById: (id) => globalThis.document.body.all((element) => element.id === id)[0] ?? null,
    }),
    FormData: class {
      constructor(form) {
        this.controls = form.all((element) => element.hasAttribute('name'));
      }
      *[Symbol.iterator]() {
        for (const control of this.controls) yield [control.name, control.value];
      }
    },
    fetch: async (path, options = {}) => {
      const headers = { ...options.headers, cookie: cookies(), origin: base };
      const response = await fetch(`${base}${path}`, { ...options, headers });
      for (const set of response.headers.getSetCookie()) keep(set.split(';')[0]);
      return response;
    },
  };
  for (const [name, value] of Object.entries(globals)) {
    Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
  }
  document.activeElement = document.body;
}

/** Waits until `done()` finds something, and returns it. */
export async function until(what, done) {
  for (let tries = 0; tries < 500; tries += 1) {
    nothingBroke();
    const found = done();
    if (found) return found;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  throw new Error(`${what} did not happen. The page says: ${document.body.textContent}`);
}

export function nothingBroke() {
  if (broken.length) throw broken[0];
}

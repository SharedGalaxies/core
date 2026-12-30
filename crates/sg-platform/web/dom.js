// Builds elements. What people write arrives here as strings and becomes text nodes, never markup:
// there is no function in this app that parses a string as HTML.

const ATTRIBUTES = new Set([
  'autocapitalize', 'autocomplete', 'checked', 'class', 'colspan', 'datetime', 'disabled', 'download',
  'for', 'hidden', 'id', 'inputmode', 'lang', 'max', 'maxlength', 'method', 'min', 'minlength',
  'multiple', 'name', 'open', 'pattern', 'placeholder', 'readonly', 'rel', 'required', 'role', 'rows',
  'scope', 'selected', 'size', 'spellcheck', 'step', 'tabindex', 'target', 'title', 'type', 'value',
]);
const ADDRESSES = new Set(['action', 'href']);

/** An address on this Platform: a path, a query or a fragment. */
const isLocal = (address) => /^(#|\?|\/(?![/\\]))/.test(address);

/** The address if a page may link to it, which takes `https:` and no credentials. */
export function httpsUrl(raw) {
  try {
    const url = new URL(raw);
    return url.protocol === 'https:' && !url.username && !url.password ? url.href : null;
  } catch {
    return null;
  }
}

function setAttribute(element, name, value) {
  if (value === null || value === undefined || value === false) return;
  if (ADDRESSES.has(name)) {
    if (!isLocal(value) && httpsUrl(value) !== value) throw new Error(`not an address: ${name}`);
  } else if (!ATTRIBUTES.has(name) && !/^(aria|data)-[a-z-]+$/.test(name)) {
    throw new Error(`not an attribute this app sets: ${name}`);
  }
  element.setAttribute(name, value === true ? '' : value);
}

/** `h('p', { class: 'line', on: { click } }, 'text', element, [more])`. Empty children are skipped. */
export function h(tag, properties = {}, ...children) {
  const element = document.createElement(tag);
  for (const [name, value] of Object.entries(properties)) {
    if (name === 'on') {
      for (const [event, listener] of Object.entries(value)) element.addEventListener(event, listener);
    } else {
      setAttribute(element, name, value);
    }
  }
  element.append(...nodes(children));
  return element;
}

function nodes(children) {
  return children
    .flat(Infinity)
    .filter((child) => child !== null && child !== undefined && child !== false && child !== '')
    .map((child) => (child instanceof Node ? child : document.createTextNode(String(child))));
}

export function fill(element, ...children) {
  element.replaceChildren(...nodes(children));
  return element;
}

/** Sets text only if it is new, so that nothing is announced or selected again. */
export function setText(element, text) {
  if (element.textContent !== text) element.textContent = text;
}

/** One of the drawings in `layout.html`. */
export function drawing(name, className, viewBox) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
  use.setAttribute('href', `#${name}`);
  svg.setAttribute('aria-hidden', 'true');
  if (className) svg.setAttribute('class', className);
  if (viewBox) svg.setAttribute('viewBox', viewBox);
  svg.append(use);
  return svg;
}

/** A link to somebody else's site, or just the words if it is not one we would open. */
export function outside(address, ...children) {
  const href = httpsUrl(address);
  if (!href) return h('span', {}, ...children);
  return h('a', { href, rel: 'noopener noreferrer', target: '_blank' }, ...children);
}

/**
 * Makes the children of `list` match `items` while keeping the elements of items that stay, and
 * with them focus, open panels and what was typed. `build(item)` returns `{ element, update(item) }`.
 */
export function reconcile(list, rows, items, key, build) {
  const focused = document.activeElement;
  const wanted = new Set(items.map(key));
  for (const [id, row] of rows) {
    if (!wanted.has(id)) {
      row.element.remove();
      rows.delete(id);
    }
  }
  items.forEach((item, at) => {
    const id = key(item);
    let row = rows.get(id);
    if (!row) {
      row = build(item);
      rows.set(id, row);
    }
    row.update(item);
    if (list.children[at] !== row.element) list.insertBefore(row.element, list.children[at] ?? null);
  });
  // Moving an element takes focus from what is in it.
  if (focused !== document.activeElement && list.contains(focused)) {
    focused.focus({ preventScroll: true });
  }
}

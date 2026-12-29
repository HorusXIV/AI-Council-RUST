// Just enough of a DOM to test functions that build elements, without a browser.

class Text {
  constructor(text) { this.textContent = text; }
}

class Element {
  constructor(tag) {
    Object.assign(this, { tag, attrs: {}, children: [], parent: null });
    this.style = { setProperty: (name, value) => (this.attrs[`style:${name}`] = value) };
  }
  setAttribute(name, value) { this.attrs[name] = String(value); }
  getAttribute(name) { return this.attrs[name] ?? null; }
  removeAttribute(name) { delete this.attrs[name]; }
  append(...nodes) {
    for (const node of nodes) {
      const child = typeof node === "string" ? new Text(node) : node;
      child.parent = this;
      this.children.push(child);
    }
  }
  appendChild(node) { this.append(node); return node; }
  remove() { if (this.parent) this.parent.children = this.parent.children.filter((c) => c !== this); this.parent = null; }
  replaceChildren(...nodes) { this.children = []; this.append(...nodes); }
  get textContent() { return this.children.map((c) => c.textContent).join(""); }
  set textContent(text) { this.children = [new Text(String(text))]; }
  get classes() { return (this.attrs.class ?? "").split(/\s+/).filter(Boolean); }
  /** All elements below this one that match "tag", ".class", "[attr]", "[attr=value]" or a combination of them. */
  querySelectorAll(selector) {
    const parts = selector.match(/^[a-z0-9]+|\.[\w-]+|\[[^\]]+\]/gi) ?? [];
    if (parts.join("") !== selector) throw new Error(`the test DOM does not know ${selector}`);
    const matches = (e) => parts.every((p) => {
      if (p[0] === ".") return e.classes.includes(p.slice(1));
      if (p[0] !== "[") return e.tag === p;
      const [name, value] = p.slice(1, -1).split("=");
      return name in e.attrs && (value === undefined || e.attrs[name] === value.replaceAll('"', ""));
    });
    const found = [];
    const walk = (e) => { for (const c of e.children) if (c instanceof Element) { if (matches(c)) found.push(c); walk(c); } };
    walk(this);
    return found;
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] ?? null; }
}

globalThis.document = {
  createElement: (tag) => new Element(tag),
  createElementNS: (_, tag) => new Element(tag),
  createTextNode: (text) => new Text(text),
};

/** Puts one element, an array of them, text or null into a container to search in. */
export function box(found) {
  const container = new Element("box");
  container.append(...[found].flat().filter((x) => x !== null && x !== undefined));
  return container;
}

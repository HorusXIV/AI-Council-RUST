// The only place where elements are made. Text always becomes a text node, so nothing that an agent, a repository or
// a model wrote can turn into markup.

const SVG = "http://www.w3.org/2000/svg";

/** Links lead to GitHub or nowhere. */
export const linkable = (url) => typeof url === "string" && url.startsWith("https://github.com/");

function fill(node, props, children) {
  for (const [name, value] of Object.entries(props ?? {})) {
    if (value === null || value === undefined || value === false) continue;
    if (name.startsWith("on") || ["src", "srcdoc", "innerHTML"].includes(name)) throw new Error(`not allowed: ${name}`);
    if (name === "href" && !linkable(value)) throw new Error("not allowed: a link to somewhere else than GitHub");
    if (name === "vars") for (const [key, v] of Object.entries(value)) node.style.setProperty(key, String(v));
    else node.setAttribute(name, value === true ? "" : String(value));
  }
  for (const child of children.flat(Infinity)) {
    if (child === null || child === undefined || child === false) continue;
    node.append(typeof child === "object" ? child : document.createTextNode(String(child)));
  }
  return node;
}

/** el("p", {class: "quiet", "data-id": 5}, "text", [more, children]); null, undefined and false are left out.
 *  `vars` sets CSS custom properties and styles: {vars: {"--depth": 2, "flex-grow": 3}}. */
export const el = (tag, props, ...children) => fill(document.createElement(tag), props, children);

/** The same for SVG elements. */
export const svg = (tag, props, ...children) => fill(document.createElementNS(SVG, tag), props, children);

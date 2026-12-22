// Runs next to a page's own scripts, which cannot see or change it. Describes
// the page as text with numbered elements, and finds them again.
globalThis.secret = (() => {
  const MOST_TEXT = 300000, MOST_ELEMENTS = 3000;
  const elements = [];
  const roles = new Set(["button", "link", "tab", "menuitem", "menuitemcheckbox", "menuitemradio",
    "checkbox", "radio", "option", "switch", "combobox", "textbox", "searchbox", "slider", "treeitem"]);
  const skipped = new Set(["SCRIPT", "STYLE", "NOSCRIPT", "TEMPLATE", "HEAD", "SVG", "CANVAS", "OBJECT"]);

  const short = (text) => {
    const line = (text || "").replace(/\s+/g, " ").trim();
    return line.length > 120 ? line.slice(0, 119) + "…" : line;
  };
  const kind = (el) => {
    const tag = el.tagName, role = el.getAttribute("role");
    if (tag === "INPUT") return el.type === "hidden" ? null : el.type;
    if (tag === "A" && el.hasAttribute("href")) return "link";
    if (tag === "BUTTON" || tag === "SUMMARY") return role && roles.has(role) ? role : "button";
    if (tag === "SELECT") return "select";
    if (tag === "TEXTAREA") return "text";
    if (role && roles.has(role)) return role;
    if (el.isContentEditable && !el.parentElement?.isContentEditable) return "text";
    if (el.hasAttribute("onclick")) return "button";
    return null;
  };
  const label = (el) => {
    const by = (el.getAttribute("aria-labelledby") || "").split(/\s+/).filter(Boolean)
      .map((id) => el.getRootNode().getElementById?.(id)?.textContent || "").join(" ");
    const button = el.tagName === "INPUT" && ["submit", "button", "reset"].includes(el.type);
    const field = ["INPUT", "SELECT", "TEXTAREA"].includes(el.tagName);
    const labels = field && el.labels ? [...el.labels].map((l) => l.innerText).join(" ") : "";
    const image = el.querySelector?.("img[alt], svg[aria-label]");
    return short(by) || short(el.getAttribute("aria-label")) || short(labels) ||
      (button && short(el.value || el.type)) || (!field && short(el.innerText)) ||
      short(el.getAttribute("placeholder")) || short(el.title) ||
      short(image?.getAttribute("alt") || image?.getAttribute("aria-label")) ||
      short(el.getAttribute("name")) || "";
  };
  const state = (el) => {
    const now = [];
    if (el.type === "checkbox" || el.type === "radio") now.push(el.checked ? "on" : "off");
    else if (el.tagName === "SELECT") {
      now.push(`"${short(el.selectedOptions[0]?.text)}" of: ` +
        [...el.options].slice(0, 30).map((o) => short(o.text)).join(" | "));
    } else if (el.type === "password") now.push(el.value ? "filled in" : "empty");
    else if (["INPUT", "TEXTAREA"].includes(el.tagName) && !["submit", "button", "reset"].includes(el.type)) {
      if (el.value) now.push(`"${short(el.value)}"`);
    }
    if (el.getAttribute("aria-expanded")) now.push(el.getAttribute("aria-expanded") === "true" ? "open" : "closed");
    if (el.getAttribute("aria-selected") === "true") now.push("selected");
    if (el.disabled || el.getAttribute("aria-disabled") === "true") now.push("disabled");
    return now.length ? ` (${now.join(", ")})` : "";
  };

  let text = "";
  const line = () => { // A bullet stays with what follows.
    if (text && !/(^|\n)(- |#+ )*$/.test(text.slice(-20))) text += "\n"; };
  const walk = (node) => {
    if (text.length > MOST_TEXT) return;
    if (node.nodeType === Node.TEXT_NODE) {
      const around = node.parentElement;
      if (around && getComputedStyle(around).visibility !== "visible") return;
      const said = node.data.replace(/\s+/g, " ");
      if (said !== " " || !/\s$/.test(text)) text += said;
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) {
      for (const child of node.childNodes) walk(child);
      return;
    }
    if (skipped.has(node.tagName.toUpperCase())) return;
    const style = getComputedStyle(node);
    if (style.display === "none") return;
    const seen = style.visibility === "visible" && style.display !== "contents";
    const block = !["inline", "inline-block", "inline-flex", "contents"].includes(style.display);
    if (block) line();
    const what = seen ? kind(node) : null;
    if (what && elements.length < MOST_ELEMENTS) {
      const name = label(node);
      elements.push({ el: node, name, what });
      text += ` [${elements.length} ${what}${name ? ": " + name : ""}${state(node)}] `;
      // What is inside is in the name, unless there is more to it.
      if (["INPUT", "SELECT", "TEXTAREA"].includes(node.tagName) || !node.querySelector("a[href], button, input") ) {
        if (block) line();
        return;
      }
    } else if (/^H[1-6]$/.test(node.tagName)) text += "#".repeat(+node.tagName[1]) + " ";
    else if (node.tagName === "LI") text += "- ";
    else if (node.tagName === "BR") line();
    else if (node.tagName === "IMG" && seen && node.alt) text += `(image: ${short(node.alt)})`;
    else if (node.tagName === "IFRAME") {
      let inside = null;
      try { inside = node.contentDocument?.body; } catch {}
      if (inside) walk(inside);
      else if (seen && node.getClientRects().length) text += "(a frame of another site, not shown)";
    }
    for (const child of node.shadowRoot ? node.shadowRoot.childNodes : node.tagName === "SLOT" && node.assignedNodes().length ? node.assignedNodes() : node.childNodes) walk(child);
    if (block || node.tagName === "TR") line();
    else if (node.tagName === "TD" || node.tagName === "TH") text += " | ";
  };

  // The element, if it is still what was described.
  const find = (number, name) => {
    const found = elements[number - 1];
    if (!found) throw new Error("there is no such element");
    if (!found.el.isConnected || label(found.el) !== name) throw new Error("the page has changed");
    if (found.el.disabled) throw new Error("it is disabled");
    return found.el;
  };

  return {
    view() {
      if (document.body) walk(document.body);
      return { title: short(document.title), url: location.href,
        text: text.replace(/[ \t]+/g, " ").replace(/ ?\n ?/g, "\n").replace(/^(- |#+ )*(-|#+)$/gm, "").replace(/(- ){2,}/g, "- ").replace(/\n{2,}/g, "\n").trim(),
        elements: elements.map((e) => [e.what, e.name]) };
    },
    // Where to click, or nothing if it was clicked, as something covers it.
    point(number, name) {
      const el = find(number, name);
      el.scrollIntoView({ block: "center", inline: "center", behavior: "instant" });
      const box = [...el.getClientRects()].find((r) => r.width > 0 && r.height > 0);
      if (box && el.ownerDocument === document) {
        const x = box.x + box.width / 2, y = box.y + box.height / 2;
        let top = document.elementFromPoint(x, y);
        while (top?.shadowRoot?.elementFromPoint(x, y) && top.shadowRoot.elementFromPoint(x, y) !== top) {
          top = top.shadowRoot.elementFromPoint(x, y);
        }
        if (top && (el === top || el.contains(top) || [...(el.labels || [])].some((l) => l.contains(top)))) {
          return [x, y];
        }
      }
      el.click();
      return null;
    },
    // Ready to be typed into, with what is there selected.
    focus(number, name) {
      const el = find(number, name);
      el.scrollIntoView({ block: "center", behavior: "instant" });
      el.focus();
      if (el.isContentEditable) el.ownerDocument.getSelection().selectAllChildren(el);
      else if (el.select) el.select();
      else throw new Error("it takes no text");
      // Typing does not work in these.
      return ["date", "time", "datetime-local", "month", "week", "color", "range"].includes(el.type);
    },
    set(number, name, value) {
      const el = find(number, name);
      el.value = value;
      if (el.value !== value) throw new Error(`it does not take ${value}`);
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
    },
    choose(number, name, choice) {
      const el = find(number, name);
      if (el.tagName !== "SELECT") throw new Error("it is no select; click it instead");
      const option = [...el.options].find((o) => short(o.text) === short(choice)) ||
        [...el.options].find((o) => o.value === choice);
      if (!option) throw new Error("it has no such option");
      option.selected = true;
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
    },
  };
})();
globalThis.secret.view()

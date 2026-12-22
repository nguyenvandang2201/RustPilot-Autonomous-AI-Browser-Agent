//! JavaScript run in the page by the executor. Nothing here is exposed to the model.

/// The shared part of [`DESCRIBE`] and [`ACTIVE_ELEMENT`]: what the policy needs to know
/// about an element (name, field type, the form it sends and where, the link target).
macro_rules! element_info {
    () => {
        r#"
const info = (e, focused) => {
  const tag = e.tagName.toLowerCase();
  const type = (e.getAttribute('type') || '').toLowerCase();
  const aria = e.getAttribute('aria-label') || '';
  const label = (e.labels && e.labels.length) ? e.labels[0].innerText : '';
  let name;
  if (focused) {
    const text = (tag === 'input' || tag === 'textarea') ? '' : (e.innerText || '').trim();
    name = aria || label || text || e.getAttribute('placeholder') || '';
  } else {
    const text = (e.innerText || (tag === 'input' && ['submit', 'button', 'image', 'reset'].includes(type) ? e.value : '') || e.getAttribute('title') || e.getAttribute('alt') || '').trim();
    name = aria || text || label;
  }
  const form = e.form || (e.closest && e.closest('form'));
  let f = null;
  if (form) {
    const fields = [...form.elements];
    const ac = x => (x.getAttribute('autocomplete') || '').toLowerCase();
    const card = x => /(^|\s)cc-/.test(ac(x)) || /card.?num|cvv|cvc|csc|so.?the/i.test((x.name || '') + ' ' + (x.id || ''));
    let action = null;
    try { action = form.getAttribute('action') !== null ? new URL(form.getAttribute('action'), document.baseURI).href : document.location.href; } catch (err) { action = null; }
    f = {
      action,
      method: (form.getAttribute('method') || 'get').toLowerCase(),
      has_password: fields.some(x => x.type === 'password'),
      has_card: fields.some(card),
      has_file: fields.some(x => x.type === 'file'),
    };
  }
  const submits = !!form && ((tag === 'button' && e.type === 'submit') || (tag === 'input' && (type === 'submit' || type === 'image')));
  const a = e.closest ? e.closest('a[href]') : null;
  const r = e.getBoundingClientRect();
  return JSON.stringify({
    box: [r.x, r.y, r.width, r.height],
    tag,
    input_type: e.getAttribute('type'),
    autocomplete: e.getAttribute('autocomplete'),
    role: e.getAttribute('role') || '',
    name: name.replace(/\s+/g, ' ').slice(0, 200),
    submits,
    href: a ? a.href : null,
    download: !!(a && a.hasAttribute('download')),
    form: f,
  });
};
"#
    };
}

/// Called on a node: describes the element an action targets (see `ElementInfo`).
pub const DESCRIBE: &str = concat!(
    "function() {",
    element_info!(),
    r#"
  let e = this.nodeType === 1 ? this : this.parentElement;
  if (!e) return null;
  e = e.closest('button,a,[role=button],[role=link],[role=menuitem],[role=tab],input,select,textarea,summary,label') || e;
  return info(e, false);
}"#
);

/// The focused element (through open shadow roots), described like [`DESCRIBE`].
pub const ACTIVE_ELEMENT: &str = concat!(
    "(() => {",
    element_info!(),
    r#"
  let e = document.activeElement;
  while (e && e.shadowRoot && e.shadowRoot.activeElement) e = e.shadowRoot.activeElement;
  if (!e || e === document.body || e === document.documentElement) return null;
  return info(e, true);
})()"#
);

/// Called on an element with the hit-test result: whether a click at that point reaches it.
pub const CONTAINS: &str = r#"function(hit) {
  if (this === hit || this.contains(hit)) return true;
  if (this.labels) for (const l of this.labels) if (l === hit || l.contains(hit)) return true;
  const own = hit.closest && hit.closest('label');
  return !!(own && own.control === this);
}"#;

pub const JS_CLICK: &str = "function() { this.click(); }";

/// Called on a form field with the value: sets it like a user would and fires input/change.
pub const FORM_INPUT: &str = r#"function(v) {
  const e = this;
  const tag = e.tagName.toLowerCase();
  const fire = () => { e.dispatchEvent(new Event('input', {bubbles: true})); e.dispatchEvent(new Event('change', {bubbles: true})); };
  const norm = x => String(x).trim().toLowerCase().normalize('NFC');
  if (tag === 'select') {
    const s = String(v).trim();
    const opts = [...e.options];
    const o = opts.find(o => o.value === s) || opts.find(o => norm(o.text) === norm(s)) || opts.find(o => norm(o.text).includes(norm(s)));
    if (!o) return 'ERR:no option matches "' + s + '". Options: ' + opts.map(o => o.text.trim()).join(' | ');
    e.value = o.value; o.selected = true; fire();
    return 'selected "' + o.text.trim() + '"';
  }
  if (tag === 'input' && (e.type === 'checkbox' || e.type === 'radio')) {
    const want = typeof v === 'boolean' ? v : ['true', '1', 'yes', 'on', 'checked'].includes(norm(v));
    if (e.checked !== want) e.click();
    if (e.checked !== want) { e.checked = want; fire(); }
    return want ? 'checked' : 'unchecked';
  }
  if (tag === 'input' || tag === 'textarea') {
    const proto = tag === 'input' ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype;
    e.focus();
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(e, String(v));
    fire();
    return 'value set';
  }
  const role = e.getAttribute('role');
  if (role === 'checkbox' || role === 'switch') {
    const want = typeof v === 'boolean' ? v : norm(v) === 'true';
    if ((e.getAttribute('aria-checked') === 'true') !== want) e.click();
    return want ? 'checked' : 'unchecked';
  }
  if (e.isContentEditable) {
    e.focus(); e.textContent = String(v);
    e.dispatchEvent(new InputEvent('input', {bubbles: true}));
    return 'text set';
  }
  return 'ERR:the element <' + tag + '> is not a form field';
}"#;

/// Visible text of the page, main content first, as JSON `{text, hidden}`: `hidden` lists
/// passages a reader of the page cannot see (transparent, tiny, clipped to a pixel or placed
/// off the page), which the executor removes from `text` and checks for injected
/// instructions.
pub const PAGE_TEXT: &str = r#"(() => {
  // innerText does not enter shadow roots: pages with web components are walked by hand,
  // along the flat tree (shadow roots instead of hosts' children, slots' assigned nodes).
  const SKIP = new Set(['SCRIPT', 'STYLE', 'TEMPLATE', 'NOSCRIPT']);
  const BLOCK = /^(block|flex|grid|list-item|table|table-row|flow-root|table-caption)/;
  const walk = (n, out) => {
    if (n.nodeType === 3) { out.push(n.data.replace(/\s+/g, ' ')); return; }
    if (n.nodeType !== 1 && n.nodeType !== 11) return;
    let block = false;
    if (n.nodeType === 1) {
      if (SKIP.has(n.tagName)) return;
      const display = getComputedStyle(n).display;
      if (display === 'none') return;
      // Slots and other `display: contents` elements have no box of their own.
      if (display !== 'contents' && n.checkVisibility && !n.checkVisibility()) return;
      block = BLOCK.test(display);
    }
    if (block) out.push('\n');
    let kids = n.shadowRoot ? n.shadowRoot.childNodes
      : n.tagName === 'SLOT' ? n.assignedNodes({ flatten: true }) : n.childNodes;
    if (n.tagName === 'SLOT' && kids.length === 0) kids = n.childNodes;
    for (const k of kids) walk(k, out);
    if (block) out.push('\n');
  };
  const textOf = (el) => {
    if (![...el.querySelectorAll('*')].some(e => e.shadowRoot)) return el.innerText;
    const out = [];
    walk(el, out);
    return out.join('').replace(/[ \t]*\n[ \t]*/g, '\n').replace(/\n{3,}/g, '\n\n').trim();
  };
  const main = document.querySelector('main, article, [role=main]');
  const pick = main || document.body;
  let text = pick ? textOf(pick) : '';
  // Frames: same-site ones are read (nested ones too), others are only named.
  const frames = (doc, depth) => {
    if (depth > 4) return;
    for (const f of doc.querySelectorAll('iframe, frame')) {
      const r = f.getBoundingClientRect();
      if (r.width < 2 || r.height < 2) continue;
      const label = f.title || f.name || f.getAttribute('src') || 'frame';
      let inner = null;
      try { inner = f.contentDocument; } catch (e) { inner = null; }
      if (inner && inner.body) {
        text += `\n\n[Frame "${label}"]\n` + textOf(inner.body);
        frames(inner, depth + 1);
      } else {
        let site = '';
        try { site = new URL(f.src, doc.baseURI).origin; } catch (e) {}
        text += `\n\n[Frame "${label}" from another site${site ? ' (' + site + ')' : ''}: its text cannot be read here; take a screenshot to see it.]`;
      }
    }
  };
  frames(document, 0);
  const hidden = [];
  if (document.body) {
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT, {
      acceptNode: (e) => {
        if (SKIP.has(e.tagName)) return NodeFilter.FILTER_REJECT;
        const cs = getComputedStyle(e);
        if (cs.display === 'none' || cs.visibility === 'hidden') return NodeFilter.FILTER_REJECT;
        const r = e.getBoundingClientRect();
        const unseen = parseFloat(cs.opacity) === 0
          || parseFloat(cs.fontSize) < 2
          || ((r.width <= 1 || r.height <= 1) && cs.overflow !== 'visible')
          || r.right + window.scrollX <= 0
          || r.bottom + window.scrollY <= 0;
        if (!unseen) return NodeFilter.FILTER_SKIP;
        const t = (e.innerText || e.textContent || '').trim();
        if (t.length >= 8 && hidden.length < 50) hidden.push(t.slice(0, 2000));
        return NodeFilter.FILTER_REJECT;
      }
    });
    while (walker.nextNode()) {}
  }
  return JSON.stringify({ text, hidden });
})()"#;

/// Resolves once the DOM had no mutations for `quiet` ms, or after `max` ms.
#[must_use]
pub fn dom_stable(quiet_ms: u64, max_ms: u64) -> String {
    format!(
        r#"new Promise(res => {{
  let last = Date.now();
  const start = last;
  const obs = new MutationObserver(() => {{ last = Date.now(); }});
  obs.observe(document, {{subtree: true, childList: true, attributes: true, characterData: true}});
  const tick = () => {{
    const now = Date.now();
    if (now - last >= {quiet_ms} || now - start >= {max_ms}) {{ obs.disconnect(); res(now - start); }}
    else setTimeout(tick, 50);
  }};
  setTimeout(tick, 50);
}})"#
    )
}

/// A 32-bit FNV-1a hash of what the page shows: URL, title, scroll position, visible text and
/// the values of form fields.
pub const FINGERPRINT: &str = r#"(() => {
  let s = location.href + '\u0001' + document.title + '\u0001' +
    Math.round(window.scrollX) + ',' + Math.round(window.scrollY) + '\u0001' +
    (document.body ? document.body.innerText : '');
  for (const e of document.querySelectorAll('input, textarea, select')) {
    s += '\u0001' + ((e.type === 'checkbox' || e.type === 'radio') ? e.checked : e.value);
  }
  for (const d of document.querySelectorAll('dialog[open], [aria-modal="true"]')) s += '\u0002' + d.textContent;
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 16777619) >>> 0; }
  return h;
})()"#;

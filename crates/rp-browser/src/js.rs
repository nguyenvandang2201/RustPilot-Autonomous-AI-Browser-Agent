//! JavaScript run in the page by the executor. Nothing here is exposed to the model.

/// Called on an element: facts the policy needs (name, tag, input type, autocomplete).
pub const DESCRIBE: &str = r#"function() {
  let e = this.nodeType === 1 ? this : this.parentElement;
  if (!e) return null;
  e = e.closest('button,a,[role=button],[role=link],[role=menuitem],[role=tab],input,select,textarea,summary,label') || e;
  const aria = e.getAttribute('aria-label') || '';
  const label = (e.labels && e.labels.length) ? e.labels[0].innerText : '';
  const text = (e.innerText || (e.tagName === 'INPUT' && ['submit','button'].includes(e.type) ? e.value : '') || e.getAttribute('title') || e.getAttribute('alt') || '').trim();
  return JSON.stringify({
    tag: e.tagName.toLowerCase(),
    input_type: e.getAttribute('type'),
    autocomplete: e.getAttribute('autocomplete'),
    role: e.getAttribute('role') || '',
    name: (aria || text || label).replace(/\s+/g, ' ').slice(0, 200)
  });
}"#;

/// The focused element (through open shadow roots), described like [`DESCRIBE`].
pub const ACTIVE_ELEMENT: &str = r#"(() => {
  let e = document.activeElement;
  while (e && e.shadowRoot && e.shadowRoot.activeElement) e = e.shadowRoot.activeElement;
  if (!e || e === document.body || e === document.documentElement) return null;
  const aria = e.getAttribute('aria-label') || '';
  const label = (e.labels && e.labels.length) ? e.labels[0].innerText : '';
  const text = (e.tagName === 'INPUT' || e.tagName === 'TEXTAREA') ? '' : (e.innerText || '').trim();
  return JSON.stringify({
    tag: e.tagName.toLowerCase(),
    input_type: e.getAttribute('type'),
    autocomplete: e.getAttribute('autocomplete'),
    role: e.getAttribute('role') || '',
    name: (aria || label || text || e.getAttribute('placeholder') || '').replace(/\s+/g, ' ').slice(0, 200)
  });
})()"#;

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

/// Visible text of the page, main content first.
pub const PAGE_TEXT: &str = r#"(() => {
  const main = document.querySelector('main, article, [role=main]');
  const pick = main || document.body;
  return pick ? pick.innerText : '';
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

const key = Symbol.for("variant1.browser.outline");
const previous = globalThis[key];
const allowed = element => {
    if (!element?.isConnected || element.isContentEditable ||
        element.closest("script,style,noscript,template,textarea,input,select,[hidden],[inert],[aria-hidden=true],[contenteditable]")) return false;
    if (element.checkVisibility && !element.checkVisibility({checkOpacity:true,checkVisibilityCSS:true})) return false;
    const css = getComputedStyle(element);
    return css.visibility === "visible" && css.opacity !== "0" && element.getClientRects().length > 0;
};
const describe = element => {
    const tag = element.localName;
    const role = element.getAttribute("role");
    const heading = /^h[1-6]$/.test(tag);
    const link = tag === "a" && element.hasAttribute("href");
    if ((!heading && !link && role !== "heading" && role !== "link") || !allowed(element)) return null;
    const level = heading ? Number(tag[1]) : role === "heading" ? Number(element.getAttribute("aria-level")) || 2 : 0;
    if (!Number.isInteger(level) || level < 0 || level > 6) return null;
    const nodes = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
    let label = "";
    for (let i = 0; i < 24 && label.length < 112; i++) {
        const text = nodes.nextNode();
        if (!text) break;
        if (allowed(text.parentElement)) label += text.substringData(0, 112);
    }
    label = label.replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069\s]+/gu, " ").trim();
    return label ? [level, Array.from(label).slice(0, 96).join("")] : null;
};
if (target >= 0) {
    if (!previous || previous.token !== token || previous.url !== location.href) return "stale";
    const row = previous.rows[target];
    const element = row?.element.deref();
    if (!element || JSON.stringify(describe(element)) !== row.descriptor) return "stale";
    element.scrollIntoView({block:"center", inline:"nearest", behavior:"instant"});
    delete globalThis[key];
    return "moved";
}
const walker = document.createTreeWalker(document.body || document.documentElement, NodeFilter.SHOW_ELEMENT);
const items = [];
const rows = [];
const counts = [0, 0];
for (let n = 0; n < 4096 && rows.length < 96; n++) {
    const element = walker.nextNode();
    if (!element) break;
    const item = describe(element);
    if (!item || ++counts[item[0] ? 0 : 1] > 48) continue;
    rows.push({element:new WeakRef(element), descriptor:JSON.stringify(item)});
    items.push(item);
}
globalThis[key] = {token, url:location.href, rows};
setTimeout(() => {
    if (globalThis[key]?.token === token) delete globalThis[key];
}, 60000);
return JSON.stringify(items);

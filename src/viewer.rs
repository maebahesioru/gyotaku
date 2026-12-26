//! 魚拓の閲覧側でだけ動く補助スクリプト。
//!
//! サイトの JS は保存時に inert 化して実行しない（CSP は `script-src 'none'`）。
//! そのため、止まった JS が担っていた最小限の操作（動画の再生・音量・シーク・
//! 全画面、畳まれた本文の展開）だけを、サイトの作りに依存しない形で復旧する。
//! あわせて、外部リンクを踏んだときは本物へ飛ばさず、その場で魚拓を取り直して
//! 魚拓のまま辿れるようにする（閲覧の履歴を本物のサイトへ漏らさない）。
//! 実行を許すのは、この応答にだけ付ける nonce を持つスクリプトだけ。

use crate::util;

/// この補助スクリプトを挿入済みかを示す目印（保存 HTML には入らない）。
const MARK: &str = "data-gy-viewer-script";

/// 応答ごとの nonce（base64url 22 桁）。
pub fn nonce() -> String {
    util::new_id()
}

/// 魚拓頁の CSP のうち、補助スクリプトの実行許可（`script-src`）と、
/// リンク先の魚拓を取りに行くための同一オリジンへの通信（`connect-src`）だけを緩める。
/// 外部への通信は引き続き塞ぐ（`connect-src 'self'`）。
pub fn csp(base: &str, nonce: &str) -> String {
    if nonce.is_empty() {
        return base.to_string();
    }
    base.replace("script-src 'none'", &format!("script-src 'nonce-{nonce}'"))
        .replace("connect-src 'none'", "connect-src 'self'")
}

/// `</body>` の直前に補助スクリプトを差し込む。挿入したら true。
pub fn inject(html: &mut String, nonce: &str) -> bool {
    if nonce.is_empty() || html.contains(MARK) {
        return false;
    }
    let Some(pos) = html.rfind("</body>") else {
        return false;
    };
    let tag = format!("<script nonce=\"{nonce}\" {MARK}>{SCRIPT}</script>");
    html.insert_str(pos, &tag);
    true
}

const SCRIPT: &str = r##"
(function () {
  'use strict';
  // 外部リンクは本物のサイトではなく、その場で取った魚拓へ繋ぐ。
  // 動画が無い頁でも効かせたいので、動画側の IIFE より前に単独で置く。
  if (window.__gyLinks) { return; }
  window.__gyLinks = 1;
  var doc = document, busy = false;
  // 横取りの対象か。自前の配信元と、断片だけの移動はそのまま通す。
  function wanted(href) {
    var u;
    try { u = new URL(href, location.href); } catch (e) { return null; }
    if (u.protocol !== 'http:' && u.protocol !== 'https:') { return null; }
    if (u.origin === location.origin) { return null; }
    return u;
  }
  function panel(url, msgText) {
    var el = doc.createElement('div');
    el.setAttribute('data-gy-link-wait', '1');
    el.style.cssText = 'position:fixed;inset:0;z-index:2147483647;background:rgba(8,9,11,.88);display:flex;align-items:center;justify-content:center;font:16px/1.6 system-ui,-apple-system,sans-serif;color:#e9e6e0';
    var box = doc.createElement('div');
    box.style.cssText = 'max-width:min(680px,88vw);padding:26px 32px;border:1px solid #35342f;border-radius:14px;background:#17171b;box-shadow:0 16px 60px rgba(0,0,0,.65)';
    var head = doc.createElement('div');
    head.textContent = 'WEBFOSSIL';
    head.style.cssText = 'font-size:12px;letter-spacing:.18em;color:#8b867d';
    var msg = doc.createElement('div');
    msg.setAttribute('data-gy-link-msg', '1');
    msg.textContent = msgText || 'リンク先の魚拓を取っています…';
    msg.style.cssText = 'margin-top:10px;font-size:18px';
    var where = doc.createElement('div');
    where.setAttribute('data-gy-link-url', '1');
    where.textContent = url;
    where.style.cssText = 'margin-top:8px;font-size:13px;color:#a7a29a;word-break:break-all';
    var foot = doc.createElement('div');
    foot.setAttribute('data-gy-link-note', '1');
    foot.textContent = '取得してから、その魚拓へ移ります（10〜60秒）。';
    foot.style.cssText = 'margin-top:14px;font-size:12px;color:#726d65';
    box.appendChild(head);
    box.appendChild(msg);
    box.appendChild(where);
    box.appendChild(foot);
    el.appendChild(box);
    doc.body.appendChild(el);
    return el;
  }
  function fail(el, url, why) {
    var msg = el.querySelector('[data-gy-link-msg]');
    if (msg) { msg.textContent = '魚拓を取得できませんでした。'; }
    var foot = el.querySelector('[data-gy-link-note]');
    if (!foot) { return; }
    foot.textContent = (why ? why + ' ' : '') + '元のページをそのまま開くことはできます。';
    var open = doc.createElement('a');
    open.href = url;
    open.target = '_blank';
    open.rel = 'noopener noreferrer';
    open.textContent = '元のページを開く';
    open.style.cssText = 'display:inline-block;margin-top:12px;padding:8px 14px;border:1px solid #3d3b36;border-radius:8px;color:#e9e6e0;text-decoration:none';
    foot.appendChild(open);
    var shut = doc.createElement('button');
    shut.type = 'button';
    shut.textContent = '閉じる';
    shut.style.cssText = 'margin:12px 0 0 10px;padding:8px 14px;border:1px solid #3d3b36;border-radius:8px;background:transparent;color:#a7a29a;font:inherit;font-size:13px;cursor:pointer';
    shut.addEventListener('click', function () { el.remove(); busy = false; });
    foot.appendChild(shut);
  }
  function take(url, msgText) {
    busy = true;
    var el = panel(url, msgText), t0 = Date.now();
    var tick = setInterval(function () {
      var foot = el.querySelector('[data-gy-link-note]');
      if (foot && el.isConnected) {
        foot.textContent = '取得中 ' + Math.round((Date.now() - t0) / 1000) + ' 秒（10〜60秒ほどかかります）';
      }
    }, 500);
    // 取得は同じサーバの API に任せる。保存物は増えるが、元の魚拓は触らない。
    fetch('/api/v1/archives', {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'accept': 'application/json' },
      body: JSON.stringify({ url: url, mode: 'snapshot' })
    }).then(function (res) {
      return res.text().then(function (text) {
        var data = null;
        try { data = JSON.parse(text); } catch (e) { data = null; }
        return { ok: res.ok, status: res.status, data: data };
      });
    }).then(function (out) {
      clearInterval(tick);
      if (out.ok && out.data && out.data.id) { location.replace('/a/' + out.data.id); return; }
      var why = (out.data && (out.data.message || out.data.error)) || ('HTTP ' + out.status);
      fail(el, url, String(why).slice(0, 160));
    }).catch(function (e) {
      clearInterval(tick);
      fail(el, url, String(e && e.message ? e.message : e).slice(0, 160));
    });
  }
  function intercept(ev) {
    if (ev.defaultPrevented || ev.button > 1) { return; }
    var a = ev.target && ev.target.closest ? ev.target.closest('a[href]') : null;
    if (!a) { return; }
    // 取得中の案内の中で出した「元のページを開く」は、そのまま通す。
    if (a.closest('[data-gy-link-wait]')) { return; }
    // 魚拓の外側（自前のヘッダ）にある「原本」などは、横取りしない。
    // 魚拓本文の中だけを魚拓化する（自前 UI のリンクは素通し）。
    if (!a.closest('.g-page')) { return; }
    var u = wanted(a.getAttribute('href'));
    if (!u) { return; }
    ev.preventDefault();
    ev.stopPropagation();
    if (busy) { return; }
    take(u.href);
  }
  doc.addEventListener('click', intercept, true);
  doc.addEventListener('auxclick', intercept, true);
  // 自前ヘッダの URL 欄も同じ経路で魚拓にする。魚拓頁の CSP は form-action 'none' なので、
  // 素のフォーム送信はブラウザに止められる（本文内の死んだフォームを生かさないための設定）。
  // ここで送信だけを横取りし、魚拓本文のフォームには一切触らない。
  function quickSubmit(ev) {
    var form = ev.target;
    if (!form || !form.classList || !form.classList.contains('g-quick')) { return; }
    var input = form.querySelector('input[name="url"]');
    var raw = input ? String(input.value || '').trim() : '';
    var u = null;
    try { u = new URL(raw, location.href); } catch (e) { u = null; }
    if (!u || (u.protocol !== 'http:' && u.protocol !== 'https:')) { return; }
    ev.preventDefault();
    ev.stopPropagation();
    if (busy) { return; }
    take(u.href, 'この URL の魚拓を取っています…');
  }
  doc.addEventListener('submit', quickSubmit, true);
})();
(function () {
  'use strict';
  if (window.__gyPop) { return; }
  window.__gyPop = 1;
  var doc = document;
  var popHost = doc.querySelector('.g-page') || doc.body;
  var panel = null;
  var openBtn = null;
  function close() {
    if (panel && panel.parentNode) { panel.parentNode.removeChild(panel); }
    if (openBtn && openBtn.setAttribute) { openBtn.setAttribute('aria-expanded', 'false'); }
    panel = null;
    openBtn = null;
  }
  function build(btn) {
    var html = btn.getAttribute('data-gy-pop') || '';
    if (!html) { return null; }
    var tpl = doc.createElement('template');
    tpl.innerHTML = html;
    var el = tpl.content ? tpl.content.firstElementChild : null;
    if (!el) { return null; }
    // 取得した中身は文字列なので script は動かないが、on* 属性だけは念のため落とす。
    var nodes = [el].concat(Array.prototype.slice.call(el.querySelectorAll('*')));
    for (var i = 0; i < nodes.length; i++) {
      var attrs = nodes[i].attributes;
      for (var j = attrs.length - 1; j >= 0; j--) {
        var nm = String(attrs[j].name || '').toLowerCase();
        if (nm.indexOf('on') === 0) { nodes[i].removeAttribute(attrs[j].name); }
      }
    }
    return el;
  }
  // 押すと中身が湧くボタン（note.com のカテゴリの矢印など）は、取得のときに開いて
  // 中身を控えてある。ここではその控えを、押された位置の近くに出し入れするだけ。
  doc.addEventListener('click', function (ev) {
    var t = ev.target;
    var btn = t && t.closest ? t.closest('[data-gy-pop]') : null;
    if (btn) {
      ev.preventDefault();
      ev.stopPropagation();
      if (openBtn === btn) { close(); return; }
      close();
      var el = build(btn);
      if (!el) { return; }
      el.setAttribute('data-gy-pop-live', '1');
      popHost.appendChild(el);
      panel = el;
      openBtn = btn;
      // サイト側の見た目は aria-expanded で切り替わる（矢印の向きなど）。
      if (btn.setAttribute) { btn.setAttribute('aria-expanded', 'true'); }
      return;
    }
    if (panel && t && !panel.contains(t)) { close(); }
  }, true);
  doc.addEventListener('keydown', function (ev) {
    if (ev.key === 'Escape' || ev.keyCode === 27) { close(); }
  }, true);
})();
(function () {
  'use strict';
  if (window.__gyCarousel) { return; }
  window.__gyCarousel = 1;
  var doc = document;
  // カルーセルの前後送りは、サイトの JS が押されてから scrollLeft を動かす作りに
  // なっていることが多い。保存した魚拓にはその JS が無いので、押しても帯が動かない。
  // 送りは「svg に『右へ』『左へ』と付いている」か「文字を持たず帯の端に居る」で見分け、
  // すぐ近くの横スクロールできる帯を 0.8 画面ぶん送る（サイト名は見ない）。
  function labelOf(btn) {
    var own = btn.getAttribute('aria-label');
    if (own) { return own; }
    var ic = btn.querySelector('[aria-label]');
    return ic ? (ic.getAttribute('aria-label') || '') : '';
  }
  function dirOf(label) {
    if (!label) { return 0; }
    if (/左|前へ|前の|prev|left/i.test(label)) { return -1; }
    if (/右|次へ|次の|next|right/i.test(label)) { return 1; }
    return 0;
  }
  function isArrow(btn) {
    if (!btn || btn.closest('a[href]')) { return false; }
    if (btn.closest('[data-gy-pop]')) { return false; }
    if (dirOf(labelOf(btn)) !== 0) { return true; }
    var txt = String(btn.textContent || '').replace(/\s+/g, '');
    if (txt.length > 0) { return false; }
    var svg = btn.querySelector('svg, img');
    if (!svg) { return false; }
    return true;
  }
  function railIn(root) {
    var best = null;
    var bestArea = 0;
    var els = root.querySelectorAll('*');
    var n = Math.min(els.length, 4000);
    for (var i = 0; i < n; i++) {
      var e = els[i];
      if (e.scrollWidth <= e.clientWidth + 8) { continue; }
      if (e.clientWidth < 160) { continue; }
      var r = e.getBoundingClientRect();
      if (r.height < 40 || r.width < 160) { continue; }
      var a = r.width * r.height;
      if (a > bestArea) { bestArea = a; best = e; }
    }
    return best;
  }
  function railFor(btn) {
    var node = btn.parentNode;
    for (var up = 0; up < 7 && node && node.nodeType === 1; up++) {
      if (node.scrollWidth > node.clientWidth + 8 && node.clientWidth >= 160) {
        return node;
      }
      var found = railIn(node);
      if (found) { return found; }
      node = node.parentNode;
    }
    return null;
  }
  doc.addEventListener('click', function (ev) {
    var t = ev.target;
    if (!t || !t.closest) { return; }
    var btn = t.closest('button, [role="button"]');
    if (!isArrow(btn)) { return; }
    var rail = railFor(btn);
    if (!rail) { return; }
    var b = btn.getBoundingClientRect();
    var q = rail.getBoundingClientRect();
    // 帯の真上・真横に居る送りだけを拾う（本文の再生・共有・音声などのアイコンボタンは触らない）。
    if (b.top > q.bottom + 80 || b.bottom < q.top - 80) { return; }
    if (b.left > q.right + 240 || b.right < q.left - 240) { return; }
    var dir = dirOf(labelOf(btn));
    if (dir === 0) {
      // 名前の無いアイコンは、帯の左右の端に寄っているものだけを送りとみなす。
      var cx = b.left + b.width / 2;
      var nearLeft = cx - q.left <= 90;
      var nearRight = q.right - cx <= 90;
      if (!nearLeft && !nearRight) { return; }
      dir = nearLeft ? -1 : 1;
    }
    var max = rail.scrollWidth - rail.clientWidth;
    // 端まで来ている向きは、サイト側の「もう動かない」挙動を尊重して素通しする。
    if (dir < 0 && rail.scrollLeft <= 1) { return; }
    if (dir > 0 && rail.scrollLeft >= max - 1) { return; }
    ev.preventDefault();
    ev.stopPropagation();
    var step = Math.round(q.width * 0.8) * dir;
    if (rail.scrollBy) { rail.scrollBy({ left: step, behavior: 'smooth' }); }
    else { rail.scrollLeft = rail.scrollLeft + step; }
  }, true);
})();
(function () {
  'use strict';
  if (window.__gyTabs) { return; }
  window.__gyTabs = 1;
  var doc = document;
  // 持ち上げ（地図の前面へ移す処理）で、タブ列と中身の器が別々の場所へ行くことがある。
  // 差し替え先は「器そのもの」に付けた data-gy-tabpane で引き、見つからなければ
  // 従来どおりタブ列の祖先（data-gy-tabhost）を使う。
  function swap(tab) {
    var tag = tab.getAttribute('data-gy-tab') || '';
    var parts = tag.split(':');
    var key = parts[0];
    var idx = parseInt(parts[1], 10);
    var host = null;
    if (!key || isNaN(idx)) {
      host = tab.closest('[data-gy-tabhost]');
      if (!host) { return; }
      key = host.getAttribute('data-gy-tabhost');
      var tabs = host.querySelectorAll('[role="tab"]');
      idx = -1;
      var i;
      for (i = 0; i < tabs.length; i++) {
        if (tabs[i] === tab) { idx = i; break; }
      }
      if (idx < 0) { return; }
    }
    var sel = '[data-gy-tabstore="' + key + '"] [data-gy-tabstate="' + idx + '"]';
    var box = doc.querySelector(sel);
    if (!box) { return; }
    var pane = doc.querySelector('[data-gy-tabpane="' + key + '"]');
    if (!pane) { host = tab.closest('[data-gy-tabhost]'); }
    var dest = pane || host;
    if (!dest) { return; }
    // 差し替えでタブ列ごと入れ替わる頁がある（実測: Google マップの左パネル）。
    // 新しいタブにも印を付け直さないと、2 回目の押下で組と番号が分からなくなる。
    var oldTabs = dest.querySelectorAll('[role="tab"]'), before = [], i2;
    for (i2 = 0; i2 < oldTabs.length; i2++) { before.push((oldTabs[i2].innerText || '').trim()); }
    if (pane) { pane.innerHTML = box.innerHTML; } else { host.innerHTML = box.innerHTML; }
    var newTabs = dest.querySelectorAll('[role="tab"]');
    for (i2 = 0; i2 < newTabs.length; i2++) {
      var want = (newTabs[i2].innerText || '').trim();
      var at = before.indexOf(want);
      newTabs[i2].setAttribute('data-gy-tab', key + ':' + (at >= 0 ? at : i2));
    }
  }
  // タブ列が器の幅からはみ出し、重なった要素に覆われる頁がある（実測: Google マップの
  // 左パネル。3 枚で 490px、器は 408px）。押した座標の下にタブが居れば、そのタブを押した
  // ことにして差し替える。タブの矩形の外（地図や本文）では何もしない。
  function tabAt(x, y) {
    var list = doc.querySelectorAll('[data-gy-tab]'), best = null, bestArea = 0, i, r, a;
    for (i = 0; i < list.length; i++) {
      r = list[i].getBoundingClientRect();
      if (r.width < 2 || r.height < 2) { continue; }
      if (x < r.left || x > r.right || y < r.top || y > r.bottom) { continue; }
      a = r.width * r.height;
      if (a > bestArea) { bestArea = a; best = list[i]; }
    }
    return best;
  }
  doc.addEventListener('click', function (ev) {
    var el = ev.target;
    if (!el || !el.closest) { return; }
    var tab = el.closest('[role="tab"]');
    if (!tab && !el.closest('iframe, a[href], input, select, textarea')) {
      tab = tabAt(ev.clientX, ev.clientY);
      if (tab) { ev.preventDefault(); ev.stopPropagation(); }
    }
    if (!tab) { return; }
    swap(tab);
  }, true);
})();
(function () {
  'use strict';
  if (window.__gyAcd) { return; }
  window.__gyAcd = 1;
  var doc = document;
  // FAQ のような開閉（アコーディオン）は、元頁の JS が止まると死ぬ（質問を押しても回答が開かない）。
  // 見た目の形（カーソル pointer の見出し＋直後の隠れた回答部）から汎用に拾い、配信時にだけ開閉させる。
  // 回答部は保存物の中に既にあるので、取得側の変更は要らない。閉じている最中だけ印（data-gy-acd）で見分ける。
  function panelOf(head) {
    var p = head.nextElementSibling;
    if (!p) { return null; }
    if (/^(SCRIPT|STYLE|TEMPLATE|IFRAME)$/.test(p.tagName)) { return null; }
    if (!((p.textContent || '').trim())) { return null; }
    var disp = window.getComputedStyle(p).display;
    if (disp !== 'none' && p.getAttribute('data-gy-acd') !== '1') { return null; }
    return p;
  }
  function headish(el) {
    if (!el || el === doc.body || el === doc.documentElement) { return false; }
    // 大きな器（FAQ の section 等）まで遡っても見出し扱いしない。回答部の誤判定を防ぐ。
    if (/^(SECTION|ARTICLE|MAIN|HEADER|FOOTER|NAV|ASIDE)$/.test(el.tagName)) { return false; }
    if (el.tagName === 'BUTTON' || el.tagName === 'SUMMARY' || el.getAttribute('role') === 'button' || el.hasAttribute('aria-expanded')) { return true; }
    if (window.getComputedStyle(el).cursor === 'pointer') { return true; }
    return /(acd|acc|accordion|faq|toggle|expand)/i.test(String(el.className || '')) || /(acd|acc|accordion|faq|toggle|expand)/i.test(String(el.id || ''));
  }
  function slide(p, open) {
    var done = function () { p.style.height = ''; p.style.transition = ''; p.style.overflow = ''; };
    if (open) {
      p.style.display = 'block';
      var h = p.offsetHeight;
      p.style.height = '0px';
      p.style.overflow = 'hidden';
      void p.offsetHeight;
      p.style.transition = 'height 250ms ease';
      p.style.height = h + 'px';
      setTimeout(done, 280);
    } else {
      p.style.height = p.offsetHeight + 'px';
      p.style.overflow = 'hidden';
      void p.offsetHeight;
      p.style.transition = 'height 250ms ease';
      p.style.height = '0px';
      setTimeout(function () { p.style.display = 'none'; done(); }, 280);
    }
  }
  doc.addEventListener('click', function (ev) {
    var el = ev.target;
    if (!el || !el.closest) { return; }
    if (el.closest('a[href], input, select, textarea, iframe')) { return; }
    var head = el, panel = null, i;
    for (i = 0; i < 6 && head; i++) {
      if (headish(head)) { panel = panelOf(head); }
      if (panel) { break; }
      head = head.parentElement;
    }
    if (!head || !panel) { return; }
    ev.preventDefault();
    var wasOpen = window.getComputedStyle(panel).display !== 'none';
    slide(panel, !wasOpen);
    panel.setAttribute('data-gy-acd', '1');
    if (head.hasAttribute('aria-expanded')) { head.setAttribute('aria-expanded', wasOpen ? 'false' : 'true'); }
  }, true);
})();
(function () {
  'use strict';
  if (window.__gyMap) { return; }
  window.__gyMap = 1;
  var doc = document;
  // 取得のうちに画像へ焼き付けた地図（本来は canvas）は、そのままでは動かない。
  // 配信時にだけ、ドラッグで移動・ホイールや ± で拡大縮小できるようにする。
  // 焼き付けた地図は 100KB 級の data URI。頁のアイコンや罫線の画像は対象外にする。
  function baked() {
    var out = [], imgs = doc.querySelectorAll('img[src^="data:image/"]'), i;
    for (i = 0; i < imgs.length; i++) {
      var src = imgs[i].getAttribute('src') || '';
      if (src.length < 8192) { continue; }
      // 大きな埋め込み枠を写し取った静止画は地図ではない。目印（data-gy-frame）が
      // 旧保存物で剥がれている場合もあるため、写し取りの jpeg も対象外にする
      // （焼き付けた地図は webp で出す）。
      if (imgs[i].getAttribute('data-gy-frame') === '1') { continue; }
      if (src.indexOf('data:image/jpeg') === 0) { continue; }
      // アイコン等の SVG を data URI で埋めた画像は焼き付けではない
      // (実測: Framer 系の装飾 SVG が地図と誤認され枠いっぱいに広げられた)。
      if (src.indexOf('data:image/svg') === 0) { continue; }
      if (!frameOf(imgs[i])) { continue; }
      out.push(imgs[i]);
    }
    return out;
  }
  // 焼き付け先の img は、幅 0 の入れ子（transform 付きの親）の中に居ることがある。
  // 実際に大きさを持つ祖先まで遡り、そこを地図の枠として使う。
  function frameOf(img) {
    var el = img.parentElement, i;
    for (i = 0; el && i < 8; i++) {
      var q = el.getBoundingClientRect();
      if (q.width >= 320 && q.height >= 200) { return el; }
      el = el.parentElement;
    }
    return null;
  }
  // img を枠の直下へ移してから広げる。幅 0 の親の中に置いたままだと 100% が 0 になる。
  function place(img, box) {
    if (img.parentNode !== box) { box.appendChild(img); }
    if (window.getComputedStyle(box).position === 'static') { box.style.position = 'relative'; }
    img.setAttribute('loading', 'eager');
    img.style.setProperty('position', 'absolute', 'important');
    img.style.setProperty('left', '0', 'important');
    img.style.setProperty('top', '0', 'important');
    img.style.setProperty('width', '100%', 'important');
    img.style.setProperty('height', '100%', 'important');
    img.style.setProperty('min-width', '0', 'important');
    img.style.setProperty('max-width', 'none', 'important');
    img.style.setProperty('max-height', 'none', 'important');
    img.style.setProperty('object-fit', 'cover', 'important');
    img.style.setProperty('transform-origin', '0 0', 'important');
  }
  function label(el) {
    if (!el || !el.getAttribute) { return ''; }
    var v = el.getAttribute('aria-label') || el.getAttribute('title') || el.textContent || '';
    return String(v).replace(/\s+/g, ' ').trim();
  }
  // 止まった拡大縮小の操作子（+ / − / 拡大 / 縮小）は、静止画の拡大縮小へ繋ぐ。
  function dirOf(text) {
    if (!text || text.length > 24) { return 0; }
    if (/ズームイン|拡大|zoom\s*in|^[+＋]$/i.test(text)) { return 1; }
    if (/ズームアウト|縮小|zoom\s*out|^[-−ー]$/i.test(text)) { return -1; }
    return 0;
  }
  function hint(host) {
    var tip = doc.createElement('div');
    tip.textContent = '静止画の地図です。ホイールか ＋ − で拡大すると、ドラッグで動かせます';
    // 地図の枠は画面より下まで伸びていることがあるので、見えている下端に合わせる。
    var q = host.getBoundingClientRect();
    var top = Math.max(12, Math.min(q.bottom, window.innerHeight) - 46);
    tip.setAttribute('style', 'position:fixed;left:' + Math.max(12, Math.round(q.left) + 12) + 'px;top:' + Math.round(top) + 'px;z-index:2147483000;max-width:360px;padding:6px 10px;border-radius:6px;background:rgba(32,33,36,.88);color:#fff;font:12px/1.5 system-ui,sans-serif;pointer-events:none;');
    doc.body.appendChild(tip);
    // 折り返して高さが変わるので、載せてから見えている範囲へ収める。
    tip.style.top = Math.round(Math.max(12, Math.min(q.bottom, window.innerHeight) - tip.offsetHeight - 12)) + 'px';
    window.setTimeout(function () { if (tip.parentNode) { tip.parentNode.removeChild(tip); } }, 6000);
  }
  function setup(img) {
    var host = frameOf(img);
    if (!host || host.getAttribute('data-gy-map') === '1') { return; }
    place(img, host);
    if (window.getComputedStyle(host).position === 'static') { host.style.position = 'relative'; }
    host.setAttribute('data-gy-map', '1');
    host.setAttribute('title', 'ドラッグで移動 / ホイールか ＋ − で拡大縮小');
    var MAX = 6, s = 1, tx = 0, ty = 0;
    img.style.setProperty('transform-origin', '0 0', 'important');
    function draw() {
      img.style.setProperty('transform', 'translate(' + tx + 'px,' + ty + 'px) scale(' + s + ')', 'important');
    }
    function clamp() {
      var W = host.clientWidth, H = host.clientHeight;
      if (s <= 1) { s = 1; tx = 0; ty = 0; return; }
      var minX = W - W * s, minY = H - H * s;
      if (tx > 0) { tx = 0; }
      if (ty > 0) { ty = 0; }
      if (tx < minX) { tx = minX; }
      if (ty < minY) { ty = minY; }
    }
    function zoomAt(px, py, factor) {
      var next = Math.min(MAX, Math.max(1, s * factor));
      if (Math.abs(next - s) < 0.0001) { return; }
      tx = px - (px - tx) * (next / s);
      ty = py - (py - ty) * (next / s);
      s = next;
      clamp(); draw();
    }
    function local(ev) {
      var q = host.getBoundingClientRect();
      return { x: ev.clientX - q.left, y: ev.clientY - q.top };
    }
    doc.addEventListener('click', function (ev) {
      var el = ev.target;
      if (!el || !el.closest) { return; }
      var btn = el.closest('button,[role="button"],a');
      if (!btn) { return; }
      var q = host.getBoundingClientRect(), b = btn.getBoundingClientRect();
      // 地図の枠の内側か、すぐ外側に並ぶ操作子だけを拾う。
      if (b.left < q.left - 80 || b.top < q.top - 80 || b.right > q.right + 80 || b.bottom > q.bottom + 80) { return; }
      var dir = dirOf(label(btn));
      if (!dir) { return; }
      ev.preventDefault();
      ev.stopPropagation();
      zoomAt(host.clientWidth / 2, host.clientHeight / 2, dir > 0 ? 1.4 : 1 / 1.4);
    }, true);
    // 地図の絵の上に居るときだけ横取りする（横に重なる操作パネルの上では頁を普通に送らせる）。
    function overMap(ev) {
      var el = doc.elementFromPoint(ev.clientX, ev.clientY);
      return !!el && (el === host || host.contains(el));
    }
    host.addEventListener('wheel', function (ev) {
      if (!overMap(ev)) { return; }
      ev.preventDefault();
      var p = local(ev);
      zoomAt(p.x, p.y, ev.deltaY < 0 ? 1.15 : 1 / 1.15);
    }, { passive: false });
    var drag = null;
    host.addEventListener('pointerdown', function (ev) {
      if (ev.button !== 0 || !overMap(ev)) { return; }
      drag = { x: ev.clientX, y: ev.clientY, tx: tx, ty: ty };
      host.style.cursor = 'grabbing';
      try { if (host.setPointerCapture) { host.setPointerCapture(ev.pointerId); } } catch (e) {}
      ev.preventDefault();
    });
    host.addEventListener('pointermove', function (ev) {
      if (!drag) { return; }
      if (s <= 1) {
        // 等倍では動かす余地が無いので、掴んだ場所を中心に少しだけ寄ってから動かす。
        var p = local(ev);
        zoomAt(p.x, p.y, 1.6);
        drag = { x: ev.clientX, y: ev.clientY, tx: tx, ty: ty };
      }
      tx = drag.tx + (ev.clientX - drag.x);
      ty = drag.ty + (ev.clientY - drag.y);
      clamp(); draw();
    });
    function stop() { drag = null; host.style.cursor = 'grab'; }
    host.addEventListener('pointerup', stop);
    host.addEventListener('pointercancel', stop);
    host.addEventListener('pointerleave', function () { if (!drag) { return; } });
    host.addEventListener('dblclick', function () { s = 1; tx = 0; ty = 0; draw(); });
    window.addEventListener('resize', function () { clamp(); draw(); });
    host.style.cursor = 'grab';
    host.style.touchAction = 'none';
    draw();
    hint(host);
  }
  // 保存した頁が持っている元の地図の URL から、純正の埋め込み地図を組み立てる。
  // 使うのは取得時に保存された href だけ。外部から取り直すことはしない。
  function coordsOf(u) {
    var d = u.match(/!3d(-?\d+(?:\.\d+)?)!4d(-?\d+(?:\.\d+)?)/);
    if (d) { return { lat: d[1], lng: d[2] }; }
    var at = u.match(/@(-?\d+(?:\.\d+)?),(-?\d+(?:\.\d+)?)/);
    if (at) { return { lat: at[1], lng: at[2] }; }
    return null;
  }
  function embedUrl() {
    var links = doc.querySelectorAll('a[href*="google.com/maps"]'), i;
    for (i = 0; i < links.length && i < 40; i++) {
      var href = links[i].getAttribute('href') || '';
      if (href.indexOf('/maps/') < 0) { continue; }
      var name = '', m = href.match(/\/maps\/place\/([^\/?#]+)/);
      if (m) {
        try { name = decodeURIComponent(m[1]); } catch (e) { name = ''; }
        name = name.replace(/\+/g, ' ').trim();
        if (name.length < 2 || name.length > 60) { name = ''; }
      }
      var ll = coordsOf(href);
      if (!name && !ll) { continue; }
      var url = 'https://www.google.com/maps?q=' + (name ? encodeURIComponent(name) : (ll.lat + ',' + ll.lng)) + '&hl=ja&output=embed';
      if (ll) { url += '&ll=' + ll.lat + ',' + ll.lng; }
      var z = href.match(/@-?\d+(?:\.\d+)?,-?\d+(?:\.\d+)?,(\d+(?:\.\d+)?)z/);
      if (z) {
        var n = Math.round(parseFloat(z[1]));
        if (n >= 3 && n <= 20) { url += '&z=' + n; }
      }
      return url;
    }
    return '';
  }
  function live(img, box) {
    var src = embedUrl();
    if (!src) { return false; }
    var wrap = doc.createElement('div');
    wrap.setAttribute('data-gy-live-map', '1');
    wrap.setAttribute('style', 'position:absolute;left:0;top:0;width:100%;height:100%;z-index:2;overflow:hidden;background:#e8eaed;');
    var f = doc.createElement('iframe');
    f.setAttribute('src', src);
    f.setAttribute('title', '地図（Google マップ）');
    f.setAttribute('loading', 'eager');
    f.setAttribute('allowfullscreen', '');
    f.setAttribute('style', 'display:block;width:100%;height:100%;border:0;');
    wrap.appendChild(f);
    box.appendChild(wrap);
    box.setAttribute('data-gy-map', 'live');
    // 元の頁には、地図の上に絶対配置の操作用 UI が残っている。埋め込みが描けたら
    // 枠ごと本文の直下へ持ち上げ、残った UI に覆われずに全域を操作できるようにする。
    // 地図の上に元から重なっている「中身のある層」も一緒に持ち上げる。地図の枠ごと
    // 前面へ出したぶん、左パネルのような内容層まで隠れてしまうため。
    function liftContent(rb) {
      var host = doc.body;
      if (!host || !rb) { return 0; }
      // 窓の大きさが変わったら、既に持ち上げた層も地図の枠に合わせ直す。
      var done = host.querySelector('[data-gy-lifted-layer]');
      if (done) {
        var off = (done.getAttribute('data-gy-lift-off') || '').split(',');
        if (off.length === 2) {
          done.style.left = Math.round(rb.left + window.pageXOffset + parseFloat(off[0])) + 'px';
          done.style.top = Math.round(rb.top + window.pageYOffset + parseFloat(off[1])) + 'px';
        }
        return 1;
      }
      var all = host.querySelectorAll('*'), i, j, cands = [], el, cs, r, tag;
      for (i = 0; i < all.length; i++) {
        el = all[i];
        if (el === wrap || wrap.contains(el) || el.contains(box) || box.contains(el)) { continue; }
        if (el.getAttribute('data-gy-lifted-layer')) { continue; }
        tag = el.tagName;
        if (tag === 'SCRIPT' || tag === 'STYLE' || tag === 'LINK' || tag === 'HTML' || tag === 'BODY') { continue; }
        cs = getComputedStyle(el);
        if (cs.position !== 'absolute' && cs.position !== 'fixed' && cs.position !== 'relative') { continue; }
        if (cs.display === 'none' || cs.visibility === 'hidden' || parseFloat(cs.opacity) === 0) { continue; }
        r = el.getBoundingClientRect();
        if (r.width < 120 || r.height < 120) { continue; }
        if (r.width * r.height < rb.width * rb.height * 0.05) { continue; }
        if (r.left < rb.left - 2 || r.top < rb.top - 2 || r.right > rb.right + 2 || r.bottom > rb.bottom + 2) { continue; }
        cands.push({ el: el, r: r });
      }
      // 枠を内包する大きな入れ物は既に落ちている。残りの中から、他の候補を抱えて
      // いる側だけを採る（入れ子の内側を何枚も持ち上げない）。
      var keep = [], k, inner, outer, covered;
      for (i = 0; i < cands.length; i++) {
        inner = cands[i].el;
        covered = false;
        for (j = 0; j < cands.length; j++) {
          outer = cands[j].el;
          if (outer !== inner && outer.contains(inner)) { covered = true; break; }
        }
        if (!covered) { keep.push(cands[i]); }
      }
      for (k = 0; k < keep.length; k++) {
        el = keep[k].el;
        r = keep[k].r;
        if ((el.innerText || '').length < 100) { continue; }
        // 保存した CSS は祖先クラスでスコープされている（保存時に .g-page 接頭辞を付ける等）。
        // 持ち上げでその祖先を失うと、移した部分木だけ素の見た目に戻る（タブ列が flex を
        // 失って細く潰れる等）。移す前に、失う祖先のクラスを要素へ写しておく。
        var anc = '', a = el.parentElement;
        while (a && a !== doc.body) {
          var ac = (a.className || '').toString().trim();
          if (ac) { anc += ' ' + ac; }
          a = a.parentElement;
        }
        if (anc) { el.className = ((el.className || '') + anc).trim(); }
        el.setAttribute('data-gy-lifted-layer', '1');
        el.setAttribute('data-gy-lift-off', (r.left - rb.left) + ',' + (r.top - rb.top));
        // 頁側の CSS はクラス指定の方が強いことがある（実測: Google マップの左パネルが 496px 指定でも 0px に潰れた）。
        // 持ち上げた層の大きさは、頁の規則に負けないよう !important で固定する。
        el.setAttribute('style', (el.getAttribute('style') || '') + ';position:absolute !important;left:' + Math.round(r.left + window.pageXOffset) + 'px !important;top:' + Math.round(r.top + window.pageYOffset) + 'px !important;width:' + Math.round(r.width) + 'px !important;height:' + Math.round(r.height) + 'px !important;z-index:2147480001 !important;');
        host.appendChild(el);
      }
      return keep.length;
    }
    function lift() {
      var r = box.getBoundingClientRect();
      wrap.setAttribute('style', 'position:absolute;left:' + Math.round(r.left + window.pageXOffset) + 'px;top:' + Math.round(r.top + window.pageYOffset) + 'px;width:' + Math.round(r.width) + 'px;height:' + Math.round(r.height) + 'px;z-index:2147480000;overflow:hidden;background:#e8eaed;');
      if (doc.body) { doc.body.appendChild(wrap); }
      wrap.setAttribute('data-gy-live-map', 'lifted');
      liftContent(r);
    }
    window.addEventListener('resize', function () {
      if (wrap.getAttribute('data-gy-live-map') === 'lifted') { lift(); }
    });
    // 埋め込みが本当に描けたかを確かめる。読めないときは静止画の地図（従来の拡大縮小）へ戻す。
    var tries = 0;
    function check() {
      var n = 0;
      try { n = f.contentWindow ? f.contentWindow.length : 0; } catch (e) { n = 0; }
      if (n > 0) { lift(); return; }
      tries += 1;
      if (tries < 5) { window.setTimeout(check, 900); return; }
      if (wrap.parentNode) { wrap.parentNode.removeChild(wrap); }
      if (box.getAttribute('data-gy-map') === 'live') { box.removeAttribute('data-gy-map'); }
      box.removeAttribute('title');
      setup(img);
    }
    window.setTimeout(check, 900);
    return true;
  }
  // 読み込み中の覆いの残骸。元の JS が読み込み完了後に消す前提なので、JS の死んだ
  // 魚拓では残り続けて全面を覆う（実測: entry.uuum.jp の .loading、#0196d9 全面）。
  // 全面 fixed・高 z-index で、文字も操作子も無いものだけを外す。
  var loaderRuns = 0;
  function dismissLoaders() {
    loaderRuns++;
    if (loaderRuns > 100) { return; }
    var all = doc.querySelectorAll('.g-page *'), i, el, cs, r, tag;
    for (i = 0; i < all.length; i++) {
      el = all[i];
      tag = el.tagName;
      if (tag === 'VIDEO' || tag === 'CANVAS' || tag === 'IMG' || tag === 'IFRAME') { continue; }
      if (el.getAttribute('data-gy-loader-off') === '1') { continue; }
      cs = window.getComputedStyle(el);
      if (!cs || cs.position !== 'fixed') { continue; }
      r = el.getBoundingClientRect();
      if (r.width < window.innerWidth * 0.9 || r.height < window.innerHeight * 0.9) { continue; }
      if (!(parseInt(cs.zIndex, 10) >= 100)) { continue; }
      if ((el.innerText || '').trim().length > 40) { continue; }
      if (el.querySelector('a,button,input,select,textarea,form,[role="button"]')) { continue; }
      el.setAttribute('data-gy-loader-off', '1');
      el.style.setProperty('display', 'none', 'important');
    }
  }
  // 頁全体に広がった半透明の覆い（ヒーローの暗転板など）。
  // 親が保存時に落ちると高さの根拠を失い頁全体の高さになり、以降の全節を
  // 半透明の黒で覆う（実測: entry.uuum.jp の #tubular-shield が 8067px）。
  // 操作子も本文も無い、画面幅いっぱいの半透明な板だけを1画面分へ戻す。
  var veilRuns = 0;
  function clampVeils() {
    veilRuns++;
    if (veilRuns > 100) { return; }
    var vw = window.innerWidth, vh = window.innerHeight;
    var all = doc.querySelectorAll('.g-page *'), i, el, cs, r, m, a;
    for (i = 0; i < all.length; i++) {
      el = all[i];
      if (el.hasAttribute('data-gy-veil-clamped')) { continue; }
      cs = window.getComputedStyle(el);
      if (!cs || (cs.position !== 'absolute' && cs.position !== 'fixed')) { continue; }
      r = el.getBoundingClientRect();
      // 狭いが頁より高い fixed の帯（モーダルの backdrop 残骸など）も覆いとして扱う。
      var narrowVeil = r.width >= 200 && r.width < vw * 0.9 && r.height > vh * 2;
      if (!narrowVeil && (r.width < vw * 0.9 || r.height <= vh * 1.5)) { continue; }
      if (!narrowVeil && r.top + window.scrollY > vh * 0.5) { continue; }
      m = /rgba\(([^)]+)\)/.exec(cs.backgroundColor || '');
      if (!m) { continue; }
      a = parseFloat(m[1].split(',')[3]);
      if (!(a > 0.02 && a < 0.97)) { continue; }
      if (narrowVeil && a > 0.6) { continue; }
      // 高さが画面2倍超の fixed 帯は中身ごと残骸（モーダル画面が画面外に置かれたまま）なので、狭い帯では操作子・テキストの有無で弾かない。
      if (!narrowVeil && el.querySelector('a,button,input,select,textarea,form,img,video,iframe,[role="button"]')) { continue; }
      if (!narrowVeil && (el.innerText || '').trim().length > 40) { continue; }
      el.setAttribute('data-gy-veil-clamped', '1');
      if (narrowVeil) {
        el.style.setProperty('display', 'none', 'important');
      } else {
        el.style.setProperty('height', vh + 'px', 'important');
        el.style.setProperty('bottom', 'auto', 'important');
      }
    }
  }
  // 全画面ヒーローに次節が食い込む残骸。
  // ヒーローは absolute で、フロー確保だった器（動画背景のコンテナ等）が
  // 保存時に落ちると直後の節がヒーローの上に来て文字同士が重なる
  // （実測: entry.uuum.jp、tubular コンテナ喪失）。
  // 画面の大半を占め上端に張り付いた absolute/fixed のすぐ後に in-flow の節が
  // 食い込んでいたら、その節の前にヒーロー分の高さの空白を入れる。
  var heroRuns = 0;
  function seatHeroes() {
    // boot は MutationObserver からも呼ばれる。印を付けたターゲットには
    // 二度触らない（変異のたび boot が再実行され、除去と再挿入で無限に回るため）。
    heroRuns++;
    if (heroRuns > 24) { return; }
    var vw = window.innerWidth, vh = window.innerHeight;
    var all = doc.querySelectorAll('.g-page *');
    for (var i = 0; i < all.length; i++) {
      var el = all[i];
      var cs = window.getComputedStyle(el);
      if (!cs || (cs.position !== 'absolute' && cs.position !== 'fixed')) { continue; }
      // 見えない背景 (opacity 0 や負 z-index) はヒーローではない。モーダルの暗転層を
      // ヒーローと誤認すると本文の前に画面一杯の空白が入り、画面が真っ白になる。
      if (cs.opacity === '0') { continue; }
      var zi = parseInt(cs.zIndex, 10);
      if (!isNaN(zi) && zi < 0) { continue; }
      if (el.hasAttribute('data-gy-veil-clamped')) { continue; }
      // 自分では何も描いていない透明な全面ラッパ（同意管理の窓など）も
      // ヒーローではない。本体に背景が無く子孫の描画被覆率が低い窓を
      // ヒーローと誤認すると、本文の前に画面一杯の空白が入る
      // （実測: Flickr の osano 窓。被覆率は下部の帯のみで約 15%）。
      if (el.tagName !== 'IMG' && el.tagName !== 'VIDEO' && el.tagName !== 'CANVAS'
          && cs.backgroundImage === 'none'
          && (cs.backgroundColor === 'transparent' || cs.backgroundColor === 'rgba(0, 0, 0, 0)')) {
        var hr = el.getBoundingClientRect();
        var harea = hr.width * hr.height, hcovered = 0;
        var hkids = el.querySelectorAll('*');
        for (var hk = 0; hk < hkids.length; hk++) {
          var hcs = window.getComputedStyle(hkids[hk]);
          if (!hcs || hcs.display === 'none' || hcs.visibility === 'hidden' || hcs.opacity === '0') { continue; }
          var hkr = hkids[hk].getBoundingClientRect();
          if (!hkr.width || !hkr.height) { continue; }
          var hx1 = Math.max(hkr.left, hr.left), hx2 = Math.min(hkr.right, hr.right);
          var hy1 = Math.max(hkr.top, hr.top), hy2 = Math.min(hkr.bottom, hr.bottom);
          if (hx2 > hx1 && hy2 > hy1) { hcovered += (hx2 - hx1) * (hy2 - hy1); }
        }
        if (harea > 0 && hcovered < harea * 0.35) { continue; }
      }
      var r = el.getBoundingClientRect();
      if (r.width < vw * 0.85 || r.height < vh * 0.6 || r.height > vh * 1.2) { continue; }
      if (r.top > vh * 0.1) { continue; }
      var bottom = r.top + r.height;
      if (bottom < vh * 0.6) { continue; }
      var sib = el.nextElementSibling, target = null;
      while (sib) {
        // 自分の入れた空白を次の節と誤認すると、毎回その前へ空白が積み上がる。
        if (sib.hasAttribute('data-gy-hero-seat')) { sib = sib.nextElementSibling; continue; }
        var scs = window.getComputedStyle(sib);
        var sr = sib.getBoundingClientRect();
        if ((scs.position === 'static' || scs.position === 'relative') && sr.height > 10) { target = sib; break; }
        sib = sib.nextElementSibling;
      }
      if (!target) { continue; }
      if (target.getAttribute('data-gy-hero-seated') === '1') { continue; }
      var prev = target.previousElementSibling;
      var isSeat = !!prev && prev.hasAttribute('data-gy-hero-seat');
      var prevH = isSeat ? prev.getBoundingClientRect().height : 0;
      var gap = bottom - (target.getBoundingClientRect().top - prevH);
      if (gap <= 4) { target.setAttribute('data-gy-hero-seated', '1'); continue; }
      if (isSeat) { prev.remove(); }
      var spacer = doc.createElement('div');
      spacer.setAttribute('data-gy-hero-seat', '1');
      spacer.style.setProperty('height', Math.round(gap) + 'px', 'important');
      spacer.style.setProperty('pointer-events', 'none', 'important');
      target.parentElement.insertBefore(spacer, target);
      target.setAttribute('data-gy-hero-seated', '1');
    }
    var marked = doc.querySelectorAll('.g-page [data-gy-hero-seat]');
    for (var j = 0; j < marked.length; j++) {
      var nxt = marked[j].nextElementSibling;
      if (!nxt || nxt.getAttribute('data-gy-hero-seated') !== '1') { marked[j].remove(); }
    }
  }
  window.addEventListener('resize', function () {
    var seated = doc.querySelectorAll('.g-page [data-gy-hero-seated]');
    for (var i = 0; i < seated.length; i++) { seated[i].removeAttribute('data-gy-hero-seated'); }
    heroRuns = 0;
    seatHeroes();
  });
  // 頁の背景が透明に落ちている頁がある（!important な宣言が未定義変数で
  // 無効化され、unset になって透明になる）。マッチする規則から最後の
  // 非 !important な背景宣言を探し、探針要素で解決して頁へ塗る。
  var rootFixRuns = 0;
  // 割合高さのチェーンが潰れた魚拓（先頭の描画子が高さ0なのに中身は溢れている）を戻す。
  // 元サイトの html/body{height:100%} はスコープで届かず、root の % 高さも
  // flex 子では効かないため、絶対値の min-height:100vh で床を作る
  // （実測: Twitch 魚拓でカルーセル全体が overflow:hidden の祖先にクリップされ消えた）。
  function fixCollapsedRoot() {
    if (++rootFixRuns > 5) { return; }
    var gp = doc.querySelector('.g-page');
    if (!gp) { return; }
    var kids = gp.children;
    for (var i = 0; i < kids.length; i++) {
      var k = kids[i];
      if (/^(SCRIPT|STYLE|LINK|TEMPLATE|META)$/.test(k.tagName)) { continue; }
      if (!k.getClientRects().length) { continue; }
      if (k.getAttribute('data-gy-rootfix') === '1') { return; }
      if (k.getBoundingClientRect().height >= 2) { return; }
      var desc = k.querySelectorAll('*');
      for (var j = 0; j < desc.length; j++) {
        if (desc[j].getBoundingClientRect().height > 10) {
          k.setAttribute('data-gy-rootfix', '1');
          k.style.setProperty('min-height', '100vh', 'important');
          return;
        }
      }
      return;
    }
  }
  var backdropRuns = 0;
  function paintBackdrop() {
    var gp = doc.querySelector('.g-page');
    if (!gp) { return; }
    var cs = window.getComputedStyle(gp);
    if (!cs) { return; }
    if (cs.backgroundColor !== 'rgba(0, 0, 0, 0)') {
      spreadBackdrop(cs.backgroundColor);
      return;
    }
    if (gp.getAttribute('data-gy-bgfix') === '1') { return; }
    backdropRuns++;
    if (backdropRuns > 5) { return; }
    var decl = '', prop = '';
    function visit(rules) {
      for (var i = 0; i < rules.length; i++) {
        var r = rules[i];
        if (r.selectorText && r.style) {
          var v = r.style.getPropertyValue('background-color');
          var p = 'background-color';
          if (!v) { v = r.style.getPropertyValue('background'); p = 'background'; }
          if (v && r.style.getPropertyPriority(p) !== 'important') {
            var m = false;
            try { m = gp.matches(r.selectorText); } catch (e) { m = false; }
            if (m) { decl = v; prop = p; }
          }
        }
        if (r.cssRules && r.cssRules.length) { visit(r.cssRules); }
      }
    }
    for (var s = 0; s < doc.styleSheets.length; s++) {
      try { visit(doc.styleSheets[s].cssRules); } catch (e) { /* 読めないシートは捨てる */ }
    }
    if (!decl) { return; }
    var probe = doc.createElement('div');
    probe.setAttribute('style', 'position:absolute;left:-9999px;top:0;width:1px;height:1px;');
    gp.appendChild(probe);
    probe.style.setProperty(prop, decl);
    var resolved = window.getComputedStyle(probe).backgroundColor;
    probe.remove();
    if (!resolved || resolved === 'rgba(0, 0, 0, 0)') { return; }
    gp.style.setProperty('background-color', resolved, 'important');
    gp.setAttribute('data-gy-bgfix', '1');
    spreadBackdrop(resolved);
  }
  // .g-page の箱より中身が縦にはみ出す頁（アプリ型サイトの仮想リスト等）
  // では、はみ出した部分は html/body の地色で塗られる。両方が透明なまま
  // .g-page にだけ地色があると、白地に淡色文字になって読めない
  // （Bluesky 実測: アプリ root が取得時の画面高さで止まり、下部が白地）。
  // 頁の地色をルートへも広げ、はみ出し部分も同じ色で塗る。
  function spreadBackdrop(color) {
    var de = doc.documentElement;
    if (de && window.getComputedStyle(de).backgroundColor === 'rgba(0, 0, 0, 0)') {
      de.style.setProperty('background-color', color, 'important');
    }
    var bd = doc.body;
    if (bd && window.getComputedStyle(bd).backgroundColor === 'rgba(0, 0, 0, 0)') {
      bd.style.setProperty('background-color', color, 'important');
    }
  }
  // ライブの html{font-size:62.5%} のような rem 基底はスコープ時に .g-page へ
  // 写ってしまい、配信側のルート (16px) では rem 寸法が全部ずれる（Twitch 実測
  // rem=16px のまま 1.6 倍化）。保存 CSS の正確に .g-page の font-size 宣言から
  // 基底候補（% / px）を拾って documentElement へ当て、勝者の単位に応じて
  // .g-page の実サイズを守る。一般則（サイト・クラス名の分岐なし）。
  function fixRootFs() {
    var gp = doc.querySelector('.g-page');
    if (!gp || gp.getAttribute('data-gy-rootfs') === '1') { return; }
    var rootBefore = parseFloat(window.getComputedStyle(doc.documentElement).fontSize) || 16;
    var gpBefore = parseFloat(window.getComputedStyle(gp).fontSize) || 0;
    var cand = null, candText = '', winner = '', winnerImp = false;
    function numUnit(t) {
      var m = /^([0-9]*\.?[0-9]+)(px|%|rem|em)$/.exec(t);
      return m ? { num: parseFloat(m[1]), unit: m[2] } : null;
    }
    function scan(rules) {
      for (var i = 0; i < rules.length; i++) {
        var r = rules[i];
        // CSSStyleRule にも cssRules（ネスト用・空でも真）があるため、規則本体の処理と分ける。
        if (r.cssRules) { scan(r.cssRules); }
        if (!r.selectorText || !r.style) { continue; }
        var sels = r.selectorText.split(','), hit = false;
        for (var j = 0; j < sels.length; j++) { if (sels[j].trim() === '.g-page') { hit = true; break; } }
        if (!hit) { continue; }
        var raw = r.style.getPropertyValue('font-size');
        if (!raw) { continue; }
        var t = raw.trim().toLowerCase(), u = numUnit(t);
        var imp = r.style.getPropertyPriority('font-size') === 'important';
        // 勝者は var() 等も含めて追う（数値でない勝者は後段でカスケードに任せる）。
        if (imp || !winnerImp) { winner = t; winnerImp = imp; }
        // 基底候補はセレクタ単独が正確に .g-page の規則の % / px だけから取る。
        // reset のリスト規則（.g-page abbr,...,.g-page{font-size:100%}）を候補にすると
        // 100% が 16px=rootBefore になり早期 return して、html=62.5% の頁で
        // ルート基底が直らない（Yahoo 実測: wrapper 1581px、sweep3）。
        if (u && cand === null && (u.unit === '%' || u.unit === 'px') && r.selectorText.trim() === '.g-page') {
          cand = u.unit === '%' ? (u.num * rootBefore / 100) : u.num; candText = t;
        }
      }
    }
    for (var s = 0; s < doc.styleSheets.length; s++) {
      try { scan(doc.styleSheets[s].cssRules); } catch (e) { /* 読めないシートは捨てる */ }
    }
    if (cand === null || Math.abs(cand - rootBefore) < 0.01) { return; }
    doc.documentElement.style.setProperty('font-size', cand + 'px', 'important');
    var w = numUnit(winner);
    if (w && w.unit === '%') {
      // % 勝者: 基底そのものなら変更前の実サイズ、body 由来なら基底比で再計算する。
      var want = (winner === candText) ? gpBefore : (w.num * cand / 100);
      if (want > 0) { gp.style.setProperty('font-size', want + 'px', 'important'); }
    } else if (w && w.unit === 'em') {
      gp.style.setProperty('font-size', (w.num * cand) + 'px', 'important');
    }
    // rem / var() 勝者はカスケード再計算で正しい実サイズになり、px は基底変更の影響を受けない。
    gp.setAttribute('data-gy-rootfs', '1');
  }
  // height:100% 連鎖の頁（配信側の .g-page は min-height だけで確定高さが
  // 無いため、子孫の % が解決できず全体が0高さに潰れる頁がある）。頁の
  // 先頭要素だけが潰れていて中身はある時、.g-page と先頭要素に height:100%
  // を当てて連鎖の受け皿にする。一般則（サイト・クラス名の分岐なし）。
  function anchorChain() {
    var gp = doc.querySelector('.g-page');
    if (!gp || gp.getAttribute('data-gy-anchor') === '1') { return; }
    if (!(gp.getBoundingClientRect().height >= 100)) { return; }
    var top = gp.firstElementChild;
    // aria-hidden のユーティリティ箱（スキップリンク等）は本文の先頭ではない。
    // 正当に 0 高さのこの箱を「潰れた先頭」と誤判定して画面高へピン留めすると、
    // 本文全体が画面外へ押し出されて真っ白になる（実測: Airbnb の site-skip-links）。
    while (top && (top.tagName === 'LINK' || top.tagName === 'STYLE' || top.tagName === 'SCRIPT' || top.getAttribute('aria-hidden') === 'true')) { top = top.nextElementSibling; }
    if (!top || top.offsetHeight !== 0) { return; }
    // 絶対配置の子を包むだけの 0 高さの器（凍結ヒーロー枠など）は潰れではない。
    // 器の scrollHeight に中身の高さが残るため、その頁はここで除外する。
    // 高さ100%の連鎖が潰れた頁は、先頭要素の scrollHeight も 0 のまま深層だけが溢れる。
    if (top.scrollHeight !== 0) { return; }
    // 絶対配置の子だけを持つ器（フォーカス時のみ現れるスキップリンク等）は、
    // 正当に高さ 0 の要素であり潰れではない。フロー内の子孫に中身がある時だけ数える
    // （実測: NHK の .blockSkip。絶対配置の <a> を中身と数えて頁全体の高さを焼き付けた）。
    var all = top.querySelectorAll('*'), i, hasContent = false;
    for (i = 0; i < all.length; i++) {
      // 絶対配置要素の内側にある子孫もまた画面外の文脈に属する。要素自身だけを
      // 見ると、fixed バナーの内側の静的なボタンや文字を「フロー内の本文」と
      // 誤認し、正当に 0 高さのオーバーレイ根まで画面高へピン留めしてしまう
      // （実測: Medium の #lanyard_root。バナー本体は fixed、その内側は全部 static）。
      var anc = all[i], outOfFlow = false;
      while (anc) {
        var acs = window.getComputedStyle(anc);
        if (acs && (acs.position === 'absolute' || acs.position === 'fixed')) { outOfFlow = true; break; }
        if (anc === top) { break; }
        anc = anc.parentElement;
      }
      if (outOfFlow) { continue; }
      if (all[i].offsetHeight > 0 || all[i].scrollHeight > 0) { hasContent = true; break; }
    }
    if (!hasContent) { return; }
    gp.style.setProperty('height', '100%', 'important');
    // .g-page が flex の頁では、先頭要素は flex item になって % の高さが
    // 解決できず 0 に潰れる。実高さ px でピン留めし、窓の追従は resize で。
    // 測る高さは先頭要素自身の現在の高さを除いた残り（ピン留め済みの高さを
    // 再度読み込むと resize のたびに育ってしまう）。
    var pinTop = function () { top.style.setProperty('height', Math.round(gp.getBoundingClientRect().height - top.getBoundingClientRect().height) + 'px', 'important'); };
    pinTop();
    window.addEventListener('resize', pinTop);
    gp.setAttribute('data-gy-anchor', '1');
  }
  // 取得の瞬間に凍結した出現アニメーションの初期状態（inline opacity:0）は、
  // 配信時に JS が死んでいるため永遠にそのままになる（実測: GitHub ヒーロー
  // Intro__content inline opacity:0。規則側に opacity は無く animationName も none）。
  // フロー内・可視・矩形あり・文字かメディアを持つ器だけを戻す。正当に隠れた
  // 要素は visibility:hidden か absolute/fixed のことが多く、条件で外れる。
  // ただし規則側 (stylesheet) で隠れた要素は起こさない。凍結アニメーションの
  // 残骸は inline 由来だけなので、inline opacity:0 の要素に限る（実測:
  // Substack の回転見出しは規則で隠れる変種まで起こして重なった）。
  var revealRuns = 0;
  function revealFrozen() {
    revealRuns++;
    if (revealRuns > 8) { return; }
    var all = doc.querySelectorAll('.g-page *');
    for (var i = 0; i < all.length; i++) {
      var el = all[i];
      if (!el.style || el.hasAttribute('data-gy-revealed')) { continue; }
      var inl = el.style.opacity;
      if (!inl || parseFloat(inl) !== 0) { continue; }
      var cs = window.getComputedStyle(el);
      if (!cs || cs.opacity !== '0' || cs.visibility !== 'visible' || cs.display === 'none') { continue; }
      if (cs.position === 'absolute' || cs.position === 'fixed') { continue; }
      var r = el.getBoundingClientRect();
      if (r.width < 80 || r.height < 20) { continue; }
      var txt = (el.innerText || '').trim();
      var media = el.querySelector('img,video,canvas,picture,[role="img"]');
      if (!txt && !media) { continue; }
      el.setAttribute('data-gy-revealed', '1');
      el.style.setProperty('opacity', '1', 'important');
    }
    // 回転する見出しなどの変種グループは、取得時の状態属性 (data-active 等) が
    // 保存側で落ちると全員が規則側で隠れたまま何も見えなくなる（実測:
    // Substack の回転見出しはキャプチャが不採用になると素の HTML が採用され、
    // 凍結マーカーを持たないまま data-active が消毒で落ちた）。親ごとに、
    // 同じ tag・class の子が並び全員 opacity:0 (display あり) なら先頭の
    // 1 本だけを起こして見えている状態に寄せる。
    var parents = doc.querySelectorAll('.g-page *');
    for (var j = 0; j < parents.length; j++) {
      var p = parents[j];
      if (p.hasAttribute('data-gy-rotfix')) { continue; }
      var kids = [];
      for (var c = p.firstElementChild; c; c = c.nextElementSibling) { kids.push(c); }
      if (kids.length < 2) { continue; }
      var fst = kids[0];
      if (typeof fst.className !== 'string') { continue; }
      var same = true;
      for (var k = 0; k < kids.length; k++) {
        if (kids[k].tagName !== fst.tagName || kids[k].className !== fst.className) { same = false; break; }
      }
      if (!same) { continue; }
      var allHidden = true;
      for (var m = 0; m < kids.length; m++) {
        var kcs = window.getComputedStyle(kids[m]);
        if (!kcs || kcs.opacity !== '0' || kcs.display === 'none' || kcs.visibility !== 'visible') { allHidden = false; break; }
      }
      if (!allHidden) { continue; }
      p.setAttribute('data-gy-rotfix', '1');
      fst.setAttribute('data-gy-revealed', '1');
      fst.style.setProperty('opacity', '1', 'important');
      fst.style.setProperty('transform', 'none', 'important');
    }
    // 逆向き: JS アニメーションで回す回転子は、保存側では全員が静止状態
    // (opacity:1) のまま親の枠に絶対配置で積み重なる (実測: Slack の動的
    // 見出しは slot 内の回転子が全員 opacity:1 で重なって読めなかった)。
    // 同じ親の中で左上が揃って重なる絶対配置のテキスト子が複数なら、
    // 先頭だけを残して他を隠す。画像 (焼き付け等) は対象外。
    for (var j2 = 0; j2 < parents.length; j2++) {
      var p2 = parents[j2];
      if (p2.hasAttribute('data-gy-stackfix')) { continue; }
      var kids2 = [];
      for (var c2 = p2.firstElementChild; c2; c2 = c2.nextElementSibling) { kids2.push(c2); }
      if (kids2.length < 2) { continue; }
      var stack = [];
      for (var n2 = 0; n2 < kids2.length; n2++) {
        var kc = kids2[n2];
        if (kc.tagName === 'IMG' || kc.tagName === 'VIDEO' || kc.tagName === 'CANVAS' || kc.tagName === 'SVG' || kc.tagName === 'PICTURE') { continue; }
        if (!(kc.textContent || '').trim()) { continue; }
        var kcs2 = window.getComputedStyle(kc);
        if (!kcs2 || kcs2.position !== 'absolute' || parseFloat(kcs2.opacity) <= 0.05 || kcs2.visibility !== 'visible' || kcs2.display === 'none') { continue; }
        var kr = kc.getBoundingClientRect();
        if (kr.width < 8 || kr.height < 8) { continue; }
        stack.push({ el: kc, x: Math.round(kr.x), y: Math.round(kr.y) });
      }
      if (stack.length < 2) { continue; }
      var changed = false;
      for (var a2 = 1; a2 < stack.length; a2++) {
        for (var b2 = 0; b2 < a2; b2++) {
          var va = stack[a2], vb = stack[b2];
          if (Math.abs(va.x - vb.x) <= 2 && Math.abs(va.y - vb.y) <= 2) {
            stack[a2].el.style.setProperty('opacity', '0', 'important');
            stack[a2].el.style.setProperty('visibility', 'hidden', 'important');
            changed = true;
            break;
          }
        }
      }
      if (changed) { p2.setAttribute('data-gy-stackfix', '1'); }
    }
  }
  // Alpine.js の x-show パネルは JS が inline display:none で出し入れする。
  // 静止した保存物では Alpine が走らず、SSR が出した 1 枚だけが開いたまま残る
  // (実測: Datadog のメガメニュー 11 枚中 1 枚だけ inline なしで全面表示)。
  // 同一親に 3 枚以上の x-show 兄弟があり大半が inline で隠れているのに
  // 少数だけ隠れていない場合は、その少数も閉じる。
  function hideLoneXShow() {
    var all = doc.querySelectorAll('.g-page [x-show]');
    var groups = new Map();
    for (var i = 0; i < all.length; i++) {
      var p = all[i].parentElement;
      if (!p) { continue; }
      if (!groups.has(p)) { groups.set(p, []); }
      groups.get(p).push(all[i]);
    }
    groups.forEach(function (list) {
      if (list.length < 3) { return; }
      var hidden = 0;
      for (var j = 0; j < list.length; j++) {
        if (list[j].style && list[j].style.display === 'none') { hidden++; }
      }
      if (hidden < list.length - 1 || hidden < 2) { return; }
      for (var k = 0; k < list.length; k++) {
        var el = list[k];
        if (el.style && el.style.display === 'none') { continue; }
        el.style.setProperty('display', 'none', 'important');
        el.setAttribute('data-gy-xhide', '1');
      }
    });
  }
  // 配信側では遅延読込が発火しないまま未読込の img が残る頁がある（実測: TVer。
  // 素材は保存済みで complete=false・naturalWidth=0 のまま）。素材は同一サーバの
  // ローカル配信なので、未読込の lazy 画像は eager に倒して読ませる。
  function eagerLazy() {
    var imgs = doc.querySelectorAll('.g-page img[loading="lazy"]');
    for (var i = 0; i < imgs.length; i++) {
      if (!imgs[i].complete) { imgs[i].setAttribute('loading', 'eager'); }
    }
  }
  function boot() {
    fixRootFs();
    dismissLoaders();
    clampVeils();
    paintBackdrop();
    fixCollapsedRoot();
    revealFrozen();
    hideLoneXShow();
    eagerLazy();
    // 判定は boot 直後ではなく少し置いてから。ヒーロー等を後から寸法決めする
    // 処理（seatHeroes 等）より先に測ると、一時的な 0 高さを潰れと誤判定する。
    setTimeout(anchorChain, 600);
    seatHeroes();
    var list = baked(), i;
    for (i = 0; i < list.length; i++) {
      var img = list[i];
      if (img.getAttribute('data-gy-baked') === '1') { continue; }
      img.setAttribute('data-gy-baked', '1');
      var box = frameOf(img);
      if (!box) { continue; }
      place(img, box);
      if (!live(img, box)) { setup(img); }
    }
  }
  boot();
  window.addEventListener('load', boot);
  // 遅れて挿し込まれる絵にも効かせる。
  if (window.MutationObserver && document.body) {
    var mo = new MutationObserver(function () { boot(); });
    mo.observe(document.body, { childList: true, subtree: true });
  }
})();
(function () {
  'use strict';
  if (window.__gyViewer) { return; }
  window.__gyViewer = 1;
  var doc = document, rootEl = doc.documentElement;
  var v = doc.querySelector('[data-gyotaku-media]') || doc.querySelector('.g-page video');
  if (!v) { return; }
  // ブラウザ標準の操作子は、このあとどちらの経路に進んでも出さない。
  // サイト側の操作バーと二重になるため、判定より前に必ず外す
  // （保存物に controls が付いている場合と、host が見つからない場合の両方に効かせる）。
  function stripAll() {
    var all = doc.querySelectorAll('video'), i, vv;
    for (i = 0; i < all.length; i++) {
      vv = all[i];
      vv.controls = false;
      vv.removeAttribute('controls');
    }
  }
  stripAll();
  function nameOf(el) {
    var s = (el.getAttribute('aria-label') || '') + ' ' + (el.getAttribute('title') || '') + ' ' + (el.getAttribute('aria-valuetext') || '');
    var t = (el.textContent || '').replace(/\s+/g, ' ').trim();
    if (t.length > 0 && t.length < 80) { s += ' ' + t; }
    return s.replace(/\s+/g, ' ').trim();
  }
  function fmt(t) {
    if (!t || !isFinite(t) || t < 0) { t = 0; }
    t = Math.floor(t);
    var h = Math.floor(t / 3600), m = Math.floor((t % 3600) / 60), s2 = t % 60;
    return (h > 0 ? h + ':' : '') + ((h > 0 && m < 10) ? '0' : '') + m + ':' + (s2 < 10 ? '0' : '') + s2;
  }
  var host = null, node = v.parentElement, i;
  for (i = 0; i < 8 && node; i++) {
    if (node.querySelectorAll('button,[role="button"],[role="slider"]').length >= 2) { host = node; break; }
    node = node.parentElement;
  }
  if (!host) { fallback(); return; }
  var play = [], mute = [], full = [], seek = [], vol = [];
  var cands = host.querySelectorAll('button,[role="button"],[role="slider"]');
  for (i = 0; i < cands.length; i++) {
    var el = cands[i], nm = nameOf(el);
    if (!nm || /リスト|プレイリスト|playlist|キュー|queue|チャット|chat/i.test(nm)) { continue; }
    if (/次の動画|今すぐ|自動再生|オートプレイ|autoplay|up next|next video|watch next/i.test(nm)) { continue; }
    if ((el.getAttribute('role') || '').toLowerCase() === 'slider') {
      if (!vol.length && /(音量|volume)/i.test(nm)) { vol.push(el); }
      else if (!seek.length && /(移動|シーク|seek|progress|再生位置|timeline)/i.test(nm)) { seek.push(el); }
      continue;
    }
    if (/(再生|一時停止)|\bplay\b|\bpause\b/i.test(nm)) { if (play.indexOf(el) < 0) { play.push(el); } }
    else if (!mute.length && /(ミュート|消音|mute)/i.test(nm)) { mute.push(el); }
    else if (!full.length && /(全画面|フルスクリーン|full ?screen)/i.test(nm)) { full.push(el); }
  }
  function togglePlay() {
    if (v.paused) { var p = v.play(); if (p && p.catch) { p.catch(function () {}); } } else { v.pause(); }
  }
  function on(el, fn) {
    el.addEventListener('click', function (ev) {
      ev.preventDefault(); ev.stopPropagation();
      try { fn(ev); } catch (e) {}
    }, true);
  }
  function ratio(el, ev) {
    var r = el.getBoundingClientRect();
    if (!r.width) { return 0; }
    var x = (ev.clientX - r.left) / r.width;
    return x < 0 ? 0 : (x > 1 ? 1 : x);
  }
  function drag(el, apply) {
    var act = false;
    el.addEventListener('pointerdown', function (ev) {
      act = true;
      try { el.setPointerCapture(ev.pointerId); } catch (e) {}
      ev.preventDefault(); ev.stopPropagation();
      try { apply(ratio(el, ev)); } catch (e2) {}
    }, true);
    el.addEventListener('pointermove', function (ev) {
      if (!act) { return; }
      ev.preventDefault(); ev.stopPropagation();
      try { apply(ratio(el, ev)); } catch (e2) {}
    }, true);
    el.addEventListener('pointerup', function () { act = false; }, true);
    el.addEventListener('pointercancel', function () { act = false; }, true);
  }
  for (i = 0; i < play.length; i++) { play[i].setAttribute('data-gy-play', 'paused'); on(play[i], togglePlay); }
  for (i = 0; i < mute.length; i++) { mute[i].setAttribute('data-gy-mute', 'on'); on(mute[i], function () { v.muted = !v.muted; }); }
  for (i = 0; i < full.length; i++) {
    full[i].setAttribute('data-gy-full', '');
    on(full[i], function () {
      if (doc.fullscreenElement) {
        var q = doc.exitFullscreen();
        if (q && q.catch) { q.catch(function () {}); }
      } else {
        try { var q2 = host.requestFullscreen(); if (q2 && q2.catch) { q2.catch(function () {}); } }
        catch (e) { try { v.requestFullscreen(); } catch (e2) {} }
      }
    });
  }
  if (seek.length) {
    seek[0].setAttribute('data-gy-seek', '');
    drag(seek[0], function (r) { var d = v.duration; if (d && isFinite(d)) { v.currentTime = r * d; } });
  }
  if (vol.length) {
    vol[0].setAttribute('data-gy-vol', '');
    // 音量の見た目は純正のハンドルが持っている。スクリプトを止めているので
    // こちらで volume を変えてもハンドルは動かない。位置だけ合わせ直す
    // （バーを描き足すのではなく、純正の表示を今の音量に追従させる）。
    var volHandle = host.querySelector(".ytp-volume-slider-handle");
    function showVol() {
      if (!volHandle) { return; }
      var track = volHandle.parentElement ? volHandle.parentElement.getBoundingClientRect().width : 0;
      if (!(track > 0)) { track = 40; }
      volHandle.style.left = Math.round(v.volume * track) + "px";
    }
    drag(vol[0], function (r) { v.muted = false; v.volume = r; showVol(); });
    showVol();
  }
  function reachable(el) {
    var r = el.getBoundingClientRect();
    if (!(r.width > 4 && r.height > 4)) { return false; }
    var t = doc.elementFromPoint(Math.round(r.left + r.width / 2), Math.round(r.top + r.height / 2));
    if (!t) { return false; }
    if (t === el || (el.contains && el.contains(t))) { return true; }
    return !!(t.closest && t.closest('[data-gy-play],[data-gy-mute],[data-gy-full],[data-gy-seek],[data-gy-vol]'));
  }
  // ネイティブ操作子に切り替えたとき、video の上に重なるサイト側の要素（止まった JS の
  // ボタンやオーバーレイ）はクリックを吸うだけで何もしない。video 矩形の数点で
  // elementsFromPoint を引き、video でも祖先でもない要素の pointer-events を切って
  // ブラウザ標準の操作子へクリックを渡す。
  function unblock() {
    var r = v.getBoundingClientRect();
    if (!(r.width > 8 && r.height > 8)) { return; }
    var pts = [], gx, gy;
    // 画面全体に散らした点＋下端の操作子帯（y が video の下寄り）も必ず含める。
    for (gx = 1; gx <= 3; gx++) {
      for (gy = 1; gy <= 5; gy++) {
        pts.push([Math.round(r.left + r.width * gx / 4), Math.round(r.top + r.height * gy / 6)]);
      }
    }
    var band = [r.bottom - 14, r.bottom - 30, r.bottom - 52];
    for (gy = 0; gy < band.length; gy++) {
      for (gx = 0; gx <= 4; gx++) {
        pts.push([Math.round(r.left + 12 + (r.width - 24) * gx / 4), Math.round(band[gy])]);
      }
    }
    var seen = [], p, list, j, el;
    for (p = 0; p < pts.length; p++) {
      list = doc.elementsFromPoint(pts[p][0], pts[p][1]);
      for (j = 0; j < list.length; j++) {
        el = list[j];
        if (el === v || (v.contains && v.contains(el)) || (el.contains && el.contains(v))) { continue; }
        if (seen.indexOf(el) >= 0) { continue; }
        seen.push(el);
        if (window.getComputedStyle(el).pointerEvents !== 'none') {
          el.setAttribute('data-gy-unblock', '');
          el.style.setProperty('pointer-events', 'none', 'important');
        }
      }
    }
  }
  // ブラウザ標準の操作子（controls）は出さない。サイトの操作バーと二重になるため。
  // 代わりに、止まった JS が残したオーバーレイを剥がし、video 自体のクリックで
  // 再生・一時停止できるようにする（操作バーはサイト側の1本だけになる）。
  // 進捗の見た目はサイト純正のものだけを使う（自前の線は重ねない）。
  // 止まった JS の代わりに、純正の「再生済み部分」の scaleX だけを進める。
  // 見つからなければ何もしない（無理に描くと二重になる）。
  // 再生済みの帯は「いま scaleX が再生位置と一致している要素」である。
  // 幅で選ぶと読み込み済みバー（常に再生済み以上に伸びている）を掴むので、
  // 比率が一致するものを選ぶ。見つからなければ何もしない（自前描画はしない）。
  var fillEl = null;
  function progressFill(box, p) {
    if (!(p > 0.01)) { return null; }
    // 一度見つけた要素は使い回す。シークで位置が飛ぶと「比率が一致する要素」が
    // 一瞬も無くなり、そのたびに別の帯（読み込み済み）を掴み直してしまうため。
    if (fillEl && fillEl.isConnected && box.contains(fillEl)) {
      if (/scaleX\(/.test(fillEl.getAttribute('style') || '')) { return fillEl; }
    }
    var all = box.querySelectorAll('*'), best = null, bestD = 0.05, j, e, st, m, v0, wdt, bestW = 0;
    for (j = 0; j < all.length; j++) {
      e = all[j];
      st = e.getAttribute ? (e.getAttribute('style') || '') : '';
      m = /scaleX\(([-0-9.eE]+)\)/.exec(st);
      if (!m) { continue; }
      v0 = parseFloat(m[1]);
      if (!(v0 > 0)) { continue; }
      wdt = e.getBoundingClientRect().width;
      if (Math.abs(v0 - p) < bestD || (Math.abs(Math.abs(v0 - p) - bestD) < 1e-9 && wdt < bestW)) {
        bestD = Math.abs(v0 - p); best = e; bestW = wdt;
      }
    }
    if (!best) {
      // 比率では決められない（シーク直後など）。重なった帯のうち、いちばん細い
      // 可視の帯を再生済みとみなす（読み込み済みの帯は常にそれ以上に伸びる）。
      // 満幅しか無ければ選ばない（読み込み済みを縮めてしまう）。
      var boxW = box.getBoundingClientRect().width, slim = null, slimW = 0;
      for (j = 0; j < all.length; j++) {
        e = all[j];
        st = e.getAttribute ? (e.getAttribute('style') || '') : '';
        m = /scaleX\(([-0-9.eE]+)\)/.exec(st);
        if (!m) { continue; }
        v0 = parseFloat(m[1]);
        if (!(v0 > 0) || !(v0 < 0.99)) { continue; }
        wdt = e.getBoundingClientRect().width;
        if (!(wdt > 2) || (boxW > 0 && wdt > boxW * 0.98)) { continue; }
        if (!slim || wdt < slimW) { slim = e; slimW = wdt; }
      }
      best = slim;
    }
    if (best) { fillEl = best; }
    return best;
  }
  // 再生中も ▶ のままだと止まって見える。純正の pause ボタンは DOM に無い
  // （スクリプトを止めているので生成されない）ので、アイコンの path を退避して
  // 2本の縦棒に差し替える。path が1本の単純なアイコンのときだけ触る。
  var PAUSE_D = 'M 12 8 L 15.5 8 L 15.5 28 L 12 28 Z M 20.5 8 L 24 8 L 24 28 L 20.5 28 Z';
  function swapPlayIcon(btn, paused) {
    var ps = btn.querySelectorAll('path'), p, base;
    if (ps.length !== 1) { return; }
    p = ps[0];
    base = p.getAttribute('data-gy-d');
    if (base === null) {
      base = p.getAttribute('d') || '';
      if (!base) { return; }
      p.setAttribute('data-gy-d', base);
    }
    p.setAttribute('d', paused ? base : PAUSE_D);
  }
  // 赤い丸（スクラバー）は再生済みバーの scaleX とは別に translateX で動く。
  // バーだけ伸ばすと丸が取り残されるので、丸の入れ物も同じ比率で動かす。
  var dotEl = null;
  function progressDot(box, p) {
    var e = null, j, all, cs, r, pr, span;
    function fits(el) {
      if (!el || !el.isConnected || !box.contains(el)) { return false; }
      r = el.getBoundingClientRect();
      if (!(r.width > 4 && r.width < 32 && r.height > 4 && r.height < 32)) { return false; }
      pr = el.parentElement ? el.parentElement.getBoundingClientRect().width : 0;
      return pr > 40;
    }
    if (fits(dotEl)) { e = dotEl; }
    else {
      dotEl = null;
      all = box.querySelectorAll('*');
      for (j = 0; j < all.length; j++) {
        cs = getComputedStyle(all[j]);
        if (cs.position !== 'absolute' || !cs.transform || cs.transform === 'none') { continue; }
        if (fits(all[j])) { e = all[j]; dotEl = e; break; }
      }
    }
    if (!e) { return false; }
    span = pr;
    e.style.setProperty('transform', 'translateX(' + (p * span).toFixed(1) + 'px)', 'important');
    return true;
  }
  function fallback() {
    v.controls = false;
    v.removeAttribute('controls');
    unblock();
    rootEl.setAttribute('data-gy-viewer', 'fallback');
    v.addEventListener('click', function (ev) { ev.preventDefault(); togglePlay(); }, true);
    // ホバーでサイト側の操作子が現れると、また video の上に重なってクリックを吸う。
    // ポインタが video の上を動くたびに（200ms まで間引いて）剥がし直す。
    var lastPeel = 0;
    doc.addEventListener('pointermove', function (ev) {
      var now = Date.now();
      if (now - lastPeel < 200) { return; }
      var rr = v.getBoundingClientRect();
      if (ev.clientX < rr.left || ev.clientX > rr.right || ev.clientY < rr.top || ev.clientY > rr.bottom) { return; }
      lastPeel = now;
      unblock();
    }, true);
  }
  function classify() {
    var reach = false, k;
    for (k = 0; k < play.length && !reach; k++) { reach = reachable(play[k]); }
    return play.length > 0 && (seek.length > 0 || vol.length > 0) && reach;
  }
  // controls は上の stripAll() で既に外してある（JS を切った場合だけ標準操作子が出る）。
  var ok = classify();
  if (!ok) {
    // サイト側の死んだオーバーレイを剥がすと、押せるようになることがある。
    unblock();
    ok = classify();
  }
  if (ok) { v.controls = false; v.removeAttribute('controls'); rootEl.setAttribute('data-gy-viewer', 'wired'); }
  else { fallback(); }
  // 経過時間の表示は、サイトごとに要素も書式も違う。再生位置に一番近い値の
  // 葉要素を選び、以後はそれを書き換える（0:01 のまま残ると壊れて見える）。
  var timeEl = null, timeHasDur = false;
  function secsOf(t) {
    var m = /^(\d{1,2}):(\d{2})(?::(\d{2}))?$/.exec(t || '');
    if (!m) { return -1; }
    return m[3] ? (+m[1]) * 3600 + (+m[2]) * 60 + (+m[3]) : (+m[1]) * 60 + (+m[2]);
  }
  function findTimeEl() {
    var all = document.body ? document.body.querySelectorAll('span,div') : [], dur = v.duration || 0;
    var best = null, bestD = 9e9, bestScore = -1, bestDur = false, j;
    for (j = 0; j < all.length; j++) {
      if (all[j].children.length) { continue; }
      var t = (all[j].textContent || '').trim(), pair = null;
      if (/^\d{1,2}:\d{2}(:\d{2})?\s*\/\s*\d{1,2}:\d{2}(:\d{2})?$/.test(t)) { pair = t.split('/'); }
      else if (!/^\d{1,2}:\d{2}(:\d{2})?$/.test(t)) { continue; }
      // ホバー時のシーク予告・残り時間・自動再生の予告などは経過時間ではない。
      var cls = String(all[j].className || '') + ' ' + String(all[j].id || '');
      if (!pair && /scrub|preview|hover|autonav|badge|duration|remaining|total|残り|予告/i.test(cls)) { continue; }
      var cur = pair ? secsOf(pair[0].trim()) : secsOf(t);
      if (cur < 0) { continue; }
      var lim = dur;
      if (pair) { var dn = secsOf(pair[1].trim()); if (dn > 0) { lim = lim || dn; } }
      if (lim > 0 && cur > lim + 2) { continue; }
      var d = Math.abs(cur - v.currentTime);
      // まず「経過時間らしい名前」を優先し、同格の中では値が近いものを選ぶ。
      // 単純に距離で選ぶと、停止中の 0:00 の予告表示が本物の 0:01 に勝ってしまう。
      var score = /(current|elapsed|経過|再生位置|position)/i.test(cls) ? 1 : 0;
      if (score > bestScore || (score === bestScore && d < bestD)) {
        bestScore = score; bestD = d; best = all[j]; bestDur = !!pair;
      }
    }
    timeEl = best; timeHasDur = bestDur;
  }
  findTimeEl();
  function paint() {
    var j;
    for (j = 0; j < play.length; j++) {
      play[j].setAttribute('data-gy-play', v.paused ? 'paused' : 'playing');
      swapPlayIcon(play[j], v.paused);
    }
    for (j = 0; j < mute.length; j++) { mute[j].setAttribute('data-gy-mute', v.muted ? 'muted' : 'on'); }
    var d = v.duration || 0;
    if (seek.length) {
      seek[0].setAttribute('aria-valuenow', String(Math.round(v.currentTime)));
      seek[0].setAttribute('aria-valuetext', fmt(v.currentTime) + ' / ' + fmt(d));
    }
    if (seek.length) {
      var p = d ? (v.currentTime / d) : 0;
      var tf = progressFill(seek[0], p);
      if (tf) {
        tf.setAttribute('style', (tf.getAttribute('style') || '').replace(/scaleX\([^)]*\)/i, 'scaleX(' + p.toFixed(4) + ')'));
      }
      progressDot(seek[0], p);
    }
    if (!timeEl || !timeEl.isConnected) { findTimeEl(); }
    if (timeEl) { timeEl.textContent = timeHasDur ? (fmt(v.currentTime) + ' / ' + fmt(d)) : fmt(v.currentTime); }
  }
  v.addEventListener('timeupdate', paint);
  // 一時停止したままシークすると timeupdate が来ないので、見た目が古い位置に残る。
  // seeked でも描き直す（templates.rs の説明と同じ「見た目は純正のまま」を保つ）。
  v.addEventListener('seeked', paint);
  v.addEventListener('durationchange', paint);
  v.addEventListener('volumechange', paint);
  v.addEventListener('play', paint);
  v.addEventListener('pause', paint);
  // ネイティブ操作子のときは、クリックはブラウザ標準に任せる（自前のトグルを重ねない）。
  // 操作バーの ▶ も進捗バーのシークも、ブラウザがそのまま扱える。
  if (ok) {
    v.addEventListener('click', function (ev) { ev.preventDefault(); togglePlay(); }, true);
  }
  function hideCover() {
    var box = v.getBoundingClientRect();
    if (!box.width || !box.height) { return; }
    var kids = host.querySelectorAll('div,img'), j;
    for (j = 0; j < kids.length; j++) {
      var e = kids[j];
      if (e === v || e.contains(v) || v.contains(e)) { continue; }
      var r = e.getBoundingClientRect();
      if (r.width < box.width * 0.7 || r.height < box.height * 0.7) { continue; }
      var cs = getComputedStyle(e);
      if (cs.position === 'static' || cs.display === 'none' || cs.visibility === 'hidden') { continue; }
      e.style.setProperty('display', 'none', 'important');
    }
  }
  v.addEventListener('playing', hideCover);
  function expandCollapsed() {
    var named = /(もっと見る|続きを読む|さらに表示|show more|read more)/i;
    var btns = doc.querySelectorAll('button,[role="button"]'), hits = [], j;
    for (j = 0; j < btns.length && hits.length < 8; j++) {
      var t = nameOf(btns[j]);
      if (t.length > 60 || !named.test(t)) { continue; }
      hits.push(btns[j]);
    }
    for (j = 0; j < hits.length; j++) {
      var b = hits[j], anc = b.parentElement, k, done = false;
      for (k = 0; k < 6 && anc; k++) {
        var cs = getComputedStyle(anc);
        if (cs.overflow !== 'visible' && anc.scrollHeight > anc.clientHeight + 8) {
          anc.style.setProperty('max-height', 'none', 'important');
          anc.style.setProperty('overflow', 'visible', 'important');
          anc.setAttribute('data-gy-expanded', '');
          done = true;
          break;
        }
        anc = anc.parentElement;
      }
      if (done) { b.style.setProperty('display', 'none', 'important'); }
    }
  }
  paint();
  expandCollapsed();
  setTimeout(expandCollapsed, 300);
})();
// 取得したときのウィンドウ幅によっては、サイトが固定パネル（サイドバー等）を
// 一時的に開いたまま本文へ重ねる。その状態が保存されると本文の先頭が隠れる。
// パネルを消すのではなく、サイト自身が通常時に取っている「畳んだ」状態
// （幅0・はみ出しは切り落とし）へ戻して、本文が隠れないようにする。
// サイトごとの分岐はしない。動画が無い頁でも効くよう別の IIFE にしてある。
(function () {
  'use strict';
  var page = document.querySelector('.g-page');
  if (!page || window.__gyLayout) { return; }
  window.__gyLayout = 1;
  function opaque(cs) {
    if (cs.backgroundImage && cs.backgroundImage !== 'none') { return true; }
    var m = /rgba?\(([^)]*)\)/.exec(cs.backgroundColor || '');
    if (!m) { return false; }
    var parts = m[1].split(',');
    return parts.length < 4 || parseFloat(parts[3]) > 0.5;
  }
  function coveringPanel(content) {
    var cr = content.getBoundingClientRect();
    if (!cr.width || cr.height < 80) { return null; }
    var xs = [2, 24, 48, 80, 116, 152, 188],
      fs = [0.1, 0.25, 0.4, 0.55, 0.7, 0.85], i, j, k;
    for (i = 0; i < xs.length; i++) {
      var x = cr.left + xs[i];
      if (x > window.innerWidth - 8) { continue; }
      for (j = 0; j < fs.length; j++) {
        var y = cr.top + cr.height * fs[j];
        if (y < 8 || y > window.innerHeight - 8) { continue; }
        var p = document.elementFromPoint(x, y);
        for (k = 0; k < 8 && p && p !== page; k++) {
          var cs = getComputedStyle(p);
          if (cs.position === 'fixed' || cs.position === 'sticky') {
            var r = p.getBoundingClientRect();
            if (opaque(cs) && r.width > 1 && r.width <= 200 && r.height >= 120 &&
              r.left < cr.left + 240 && r.right > cr.left + 8 &&
              !p.contains(content) && !p.querySelector('video,audio,canvas')) {
              return p;
            }
            break;
          }
          p = p.parentElement;
        }
      }
    }
    return null;
  }
  function collapse(panel) {
    panel.style.setProperty('width', '0px', 'important');
    panel.style.setProperty('min-width', '0px', 'important');
    panel.style.setProperty('overflow', 'hidden', 'important');
    panel.style.setProperty('pointer-events', 'none', 'important');
    panel.setAttribute('data-gy-collapsed', '1');
  }
  function run() {
    var content = page.querySelector('.g-content') || page, n, hits = 0;
    while (hits < 3 && (n = coveringPanel(content))) {
      collapse(n);
      hits += 1;
      content = page.querySelector('.g-content') || page;
    }
    if (hits) { page.setAttribute('data-gy-layout', 'collapsed'); }
  }
  // 重なるパネルは「画面外の位置に置かれたまま」保存されることがある。
  // その場合、読み込み直後の画面には現れず、スクロールして初めて本文へ乗る。
  // 一度きりの判定では取り逃すので、畳めるまでスクロールのたびに見直す。
  var settled = false, queued = 0;
  function attempt() {
    if (settled) { return; }
    run();
    settled = !!page.querySelector('[data-gy-collapsed]');
  }
  function onScroll() {
    if (settled || queued) { return; }
    queued = setTimeout(function () { queued = 0; attempt(); }, 120);
  }
  attempt();
  setTimeout(attempt, 400);
  setTimeout(attempt, 1500);
  addEventListener('scroll', onScroll, { passive: true });
  addEventListener('resize', onScroll, { passive: true });
})();
// .g-page は transform で固定配置の基準を内側に閉じ込めている。その副作用で、
// 画面外へ逃がしてある fixed の中身（Bootstrap の offcanvas は translateX(100%)
// で待機する）まで頁のスクロール幅に算入され、横スクロールバーが出る。
// ただし無条件に切り落とすと、広い表やコードを横スクロールで読む導線が死ぬ。
// 溢れの原因が「画面外で待機している fixed/sticky・不可視要素」だけのときに
// 限って clip を当てる（実測: 野獣大百科の魚拓が clientWidth 1425 / scrollWidth 1725）。
(function () {
  'use strict';
  var page = document.querySelector('.g-page');
  if (!page || window.__gyClip) { return; }
  window.__gyClip = 1;
  function tucked(p) {
    var cs = getComputedStyle(p);
    if (cs.position === 'fixed' || cs.position === 'sticky') { return true; }
    if (cs.visibility === 'hidden' || cs.visibility === 'collapse') { return true; }
    return parseFloat(cs.opacity) === 0;
  }
  function tuckedSubtree(el) {
    for (var p = el; p && p !== page; p = p.parentElement) {
      if (tucked(p)) { return true; }
    }
    return false;
  }
  // 溢れている要素が全部「待機中」なら、切り落としても読める中身は減らない。
  function onlyTucked() {
    var doc = document.documentElement,
      vw = doc.clientWidth, all = page.getElementsByTagName('*'),
      i, r, seen = 0;
    if (doc.scrollWidth <= vw + 1) { return false; }
    for (i = 0; i < all.length; i++) {
      r = all[i].getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0 || r.right <= vw + 1) { continue; }
      seen += 1;
      if (!tuckedSubtree(all[i])) { return false; }
    }
    return seen > 0;
  }
  function run() {
    if (page.getAttribute('data-gy-clip')) { return; }
    if (!onlyTucked()) { return; }
    page.style.setProperty('overflow-x', 'clip', 'important');
    page.setAttribute('data-gy-clip', '1');
  }
  run();
  setTimeout(run, 600);
  setTimeout(run, 1800);
  addEventListener('resize', run, { passive: true });
})();
// 取得した瞬間のウィンドウ幅で焼かれた固定要素は、配信時の幅・スクロールで
// 取り残される（X の下部バーは 40px 左へずれ、頁の末尾に貼り付いていた）。
// 幅が祖先の箱とほぼ同じ fixed 要素はその箱の中央へ引き直し、頁ラッパーの
// transform に閉じ込められた fixed は画面の下辺・上辺へ貼り直す。サイトごとの
// 分岐はしない。数値ではなく「揃うべき箱」と「見えている画面」を見る。
(function () {
  'use strict';
  var page = document.querySelector('.g-page') || document.body;
  if (!page || window.__gyFixed) { return; }
  window.__gyFixed = 1;
  function isPx(v) {
    return /^\d+(\.\d+)?px$/.test(v || '');
  }
  // transform などを持つ祖先の中では、fixed は画面でなくその箱を基準に解釈される。
  function trappedBy(el) {
    for (var a = el.parentElement; a && a !== document.body; a = a.parentElement) {
      var cs = getComputedStyle(a);
      if (cs.transform !== 'none' || cs.filter !== 'none' ||
        cs.perspective !== 'none' || /paint|layout|strict|content/.test(cs.contain)) {
        return a;
      }
    }
    return null;
  }
  var pinned = [];
  function anchorOne(el) {
    var st = el.style;
    if (!isPx(st.left) || !isPx(st.width) || !el.offsetWidth) { return false; }
    var a = el.parentElement, i;
    for (i = 0; i < 8 && a && a !== document.body && a !== page; i++) {
      var aw = a.offsetWidth;
      if (aw > 300 && Math.abs(aw - el.offsetWidth) <= 12) {
        if (getComputedStyle(a).position === 'fixed') { return false; }
        var r = a.getBoundingClientRect();
        var next = r.left + a.clientLeft + (a.clientWidth - el.offsetWidth) / 2;
        if (Math.abs(next - parseFloat(st.left)) <= 1) { return false; }
        st.left = Math.round(next * 10) / 10 + 'px';
        el.setAttribute('data-gy-anchored', '1');
        return true;
      }
      a = a.parentElement;
    }
    return false;
  }
  function pinOne(el) {
    if (el.getAttribute('data-gy-pinned')) { return false; }
    var cb = trappedBy(el);
    if (!cb) { return false; }
    var cs = getComputedStyle(el);
    var rec = { el: el, cb: cb, mode: '', off: 0, right: null, restTop: 0, restLeft: 0, cbW: 0 };
    // Chrome は position 指定のある要素の inset を使用値で返すので、
    // 「bottom だけが書かれている」は inline style で見る。
    var b = parseFloat(el.style.bottom);
    if (isPx(el.style.bottom) && !el.style.top && !isNaN(b)) {
      rec.mode = 'bottom'; rec.off = b;
    } else if (cb === page && cs.top !== 'auto' &&
      (cs.bottom === 'auto' || cs.height !== 'auto' ||
        parseFloat(cs.top) <= parseFloat(cs.bottom))) {
      // 上辺に張り付く fixed（右上の常駐ボタン等）は、頁ラッパーの transform に
      // 閉じ込められると文書と一緒に流れて消える。読み込み時に見えていた画面上の
      // 高さ（スクロール位置で補正した箱の上端＋オフセット）へ貼り直し続ける。
      rec.mode = 'top';
      // top と height が両方決まっている要素は、CSS の規則で bottom が無視され
      // 上辺錨になる（YouTube watch 頁の #masthead-container は top:0 /
      // bottom:-56px / height:56px で、bottom の数値だけ見て下辺錨に誤判定すると
      // ヘッダーが画面の下辺へ落ちる）。height が auto の伸縮要素だけ従来どおり
      // top と bottom の小さい方で判定する。
      var cbr0 = cb.getBoundingClientRect();
      // off は computed の top でなく、ピン留め直前の見た目の位置（CB 上端からの
      // 実測オフセット）から取る。Chrome の返す inset の使用値は、凍結された
      // 大型アプリ（YouTube watch 頁の #masthead-container）では実際の表示位置と
      // かけ離れた値（実測 977px、表示は 0 相当）になることがあり、そのまま使うと
      // ヘッダーが頁の下部へ落ちる。transform の平行移動は位置指定ではないので差し引く。
      var r0 = el.getBoundingClientRect();
      var ty0 = 0;
      var m0 = /matrix\(([^)]*)\)/.exec(cs.transform || '');
      if (m0) { var parts0 = m0[1].split(','); ty0 = parseFloat(parts0[5]) || 0; }
      rec.off = Math.round((r0.top - ty0 - cbr0.top) * 10) / 10;
      rec.restTop = cbr0.top + window.scrollY;
    } else if (cb === page && cs.bottom !== 'auto' &&
      (cs.top === 'auto' || parseFloat(cs.bottom) < parseFloat(cs.top))) {
      rec.mode = 'bottom'; rec.off = parseFloat(cs.bottom) || 0;
    } else { return false; }
    if (cs.right !== 'auto' &&
      (cs.left === 'auto' || parseFloat(cs.right) <= parseFloat(cs.left))) {
      rec.right = parseFloat(cs.right) || 0;
      var cbr1 = cb.getBoundingClientRect();
      rec.restLeft = cbr1.left + window.scrollX;
      rec.cbW = cbr1.width;
    }
    pinned.push(rec);
    el.setAttribute('data-gy-pinned', '1');
    return true;
  }
  function placeAll() {
    for (var i = 0; i < pinned.length; i++) {
      var p = pinned[i], el = p.el, cbr = p.cb.getBoundingClientRect();
      if (p.mode === 'bottom') {
        var top = window.innerHeight - el.offsetHeight - p.off - cbr.top;
        el.style.top = Math.round(top * 10) / 10 + 'px';
        el.style.bottom = 'auto';
      } else {
        el.style.top = Math.round((p.off + p.restTop - cbr.top) * 10) / 10 + 'px';
      }
      if (p.right !== null) {
        var wantRight = p.restLeft + p.cbW - p.right;
        el.style.left = Math.round((wantRight - el.offsetWidth - cbr.left) * 10) / 10 + 'px';
        el.style.right = 'auto';
      }
    }
  }
  function run() {
    var all = page.getElementsByTagName('*'), i, el, st, n = 0;
    for (i = 0; i < all.length; i++) {
      el = all[i];
      if (getComputedStyle(el).position !== 'fixed') { continue; }
      st = el.getAttribute('style');
      if (st && st.indexOf('left') >= 0 && anchorOne(el)) { n += 1; }
      pinOne(el);
    }
    if (n) { page.setAttribute('data-gy-anchored-n', String(n)); }
    placeAll();
  }
  run();
  setTimeout(run, 600);
  setTimeout(run, 1800);
  var queued = 0;
  addEventListener('scroll', function () {
    if (queued) { return; }
    queued = setTimeout(function () { queued = 0; placeAll(); }, 60);
  }, { passive: true });
  addEventListener('resize', function () {
    if (queued) { return; }
    queued = setTimeout(function () { queued = 0; run(); }, 150);
  }, { passive: true });
})();
(function () {
  // 写し取った埋め込み枠に実動画の素材参照があれば、静止画を動画へ戻す（配信時だけ）。
  // 自動再生は muted でなければブラウザに止められるので、プロパティで確実に付ける。
  function swapVideos() {
    var vids = document.querySelectorAll('img[data-gy-vsrc]');
    for (var i = 0; i < vids.length; i++) {
      var img = vids[i];
      var vs = img.getAttribute('data-gy-vsrc');
      if (!vs) { continue; }
      var v = document.createElement('video');
      for (var ai = 0; ai < img.attributes.length; ai++) {
        var at = img.attributes[ai];
        if (at.name === 'src' || at.name === 'data-gy-vsrc') { continue; }
        v.setAttribute(at.name, at.value);
      }
      v.src = vs;
      v.poster = img.getAttribute('src') || '';
      v.muted = true;
      v.autoplay = true;
      v.loop = true;
      v.playsInline = true;
      v.setAttribute('preload', 'auto');
      if (img.parentElement) { img.parentElement.replaceChild(v, img); }
    }
  }
  swapVideos();
  // 素材化した動画は preload="none" のままだと魚拓では二度と読み込まれない（ライブはJSが外す前提）。外して先頭フレームを出させる。
  function fixLocalVideos() {
    var vids = document.querySelectorAll('video');
    for (var i = 0; i < vids.length; i++) {
      var v = vids[i];
      var s = v.getAttribute('src') || '';
      if (s.indexOf('/r/') !== 0) { continue; }
      v.removeAttribute('preload');
      v.muted = true;
      if (v.hasAttribute('autoplay')) { v.setAttribute('playsinline', ''); }
    }
  }
  fixLocalVideos();
  function fitFrames() {
    var imgs = document.querySelectorAll('img[data-gy-frame="1"], video[data-gy-frame="1"]');
    var gp = document.querySelector('.g-page');
    if (!gp) { return; }
    for (var i = 0; i < imgs.length; i++) {
      var img = imgs[i], parent = img.parentElement;
      if (!parent) { continue; }
      // 保存CSSのメディアクエリで凍結元の器が消えていることがある（ライブでは実行時のJSが表示する）。祖先を起こす。
      var anc = parent;
      while (anc && anc !== gp) {
        if (window.getComputedStyle(anc).display === 'none') {
          anc.style.setProperty('display', 'block', 'important');
        }
        anc = anc.parentElement;
      }
      if (!img.offsetParent) { continue; }
      if (img.offsetLeft < 0 || img.offsetTop < 0 ||
          img.offsetLeft + img.offsetWidth > parent.clientWidth + 1 ||
          img.offsetTop + img.offsetHeight > parent.clientHeight + 1) {
        if (!img.dataset.gyH && img.offsetHeight > 0) {
          img.dataset.gyH = img.offsetHeight;
          // 窓高に近い背丈の凍結枠（ヒーロー背景など）だけ、窓に合わせて伸ばす。
          img.dataset.gyTall = img.offsetHeight >= window.innerHeight * 0.6 ? '1' : '';
        }
        var keepH = parseFloat(img.dataset.gyH) || img.offsetHeight;
        var gr = gp.getBoundingClientRect(), pr = parent.getBoundingClientRect();
        var scale = gp.offsetWidth ? gr.width / gp.offsetWidth : 1;
        if (!(scale > 0)) { scale = 1; }
        var H = keepH;
        if (img.dataset.gyTall === '1') {
          H = Math.max(keepH, window.innerHeight / scale);
        }
        img.style.setProperty('left', (-(pr.left - gr.left) / scale) + 'px', 'important');
        img.style.setProperty('top', (-(pr.top - gr.top) / scale) + 'px', 'important');
        img.style.setProperty('width', gp.offsetWidth + 'px', 'important');
        img.style.setProperty('height', H + 'px', 'important');
        img.style.setProperty('object-fit', 'cover', 'important');
        // 凍結で枠が潰れ、上の overflow:hidden の祖先に切られることがある（広告帯など）。
        // 潰れた祖先（元の高さの6割未満）だけ、画像の下端まで戻す。
        var ir = img.getBoundingClientRect();
        var anc2 = parent;
        while (anc2 && anc2 !== gp) {
          var acs = window.getComputedStyle(anc2);
          var ar = anc2.getBoundingClientRect();
          if ((acs.overflowY === 'hidden' || acs.overflowY === 'clip') && ar.height > 0 && ar.height < keepH * scale * 0.6 && ar.bottom < ir.bottom - 1 && ar.top <= ir.top + 1) {
            anc2.style.setProperty('height', ((ir.bottom - ar.top) / scale) + 'px', 'important');
            anc2.style.setProperty('box-sizing', 'border-box', 'important');
          }
          anc2 = anc2.parentElement;
        }
        if (img.dataset.gyTall === '1') {
          // 画像だけ伸ばすとヒーロー節の下にはみ出す。同じ上端の節側の箱は全部同じ高さへ合わせる
          // （流れを決める箱がどれかは頁次第で、1つだけ選ぶと外して本文に被さる。同じ上端で
          // 　H未満の直下の箱と、前回こちらで伸ばした箱を、今回の高さへ伸ばし直す）。
          var pTop = parent.getBoundingClientRect().top;
          var kids = gp.children;
          var touched = 0;
          for (var gi = 0; gi < kids.length; gi++) {
            var gel = kids[gi];
            if (gel === parent || gel.contains(img)) { continue; }
            if (Math.abs(gel.getBoundingClientRect().top - pTop) >= 2) { continue; }
            if (gel.offsetHeight < H || gel.dataset.gyH || (gel.style.height && gel.offsetHeight > H)) {
              if (!gel.dataset.gyH) { gel.dataset.gyH = String(gel.offsetHeight); }
              gel.style.setProperty('box-sizing', 'border-box', 'important');
              gel.style.setProperty('height', H + 'px', 'important');
              touched++;
            }
          }
          if (!touched) {
            var anchor = null;
            for (var ki = 0; ki < kids.length && !anchor; ki++) {
              var kid = kids[ki];
              var kbase = kid.dataset.gyH ? parseFloat(kid.dataset.gyH) : kid.offsetHeight;
              if (Math.abs(kbase - keepH) < 1.5 && Math.abs(kid.getBoundingClientRect().top - pTop) < 2) { anchor = kid; }
            }
            if (!anchor) {
              var pool = gp.querySelectorAll('*');
              for (var pi = 0; pi < pool.length && !anchor; pi++) {
                var pel = pool[pi];
                var pbase = pel.dataset.gyH ? parseFloat(pel.dataset.gyH) : pel.offsetHeight;
                if (Math.abs(pbase - keepH) < 1.5 && Math.abs(pel.getBoundingClientRect().top - pTop) < 2) { anchor = pel; }
              }
            }
            if (anchor) {
              if (!anchor.dataset.gyH) { anchor.dataset.gyH = String(anchor.offsetHeight); }
              anchor.style.setProperty('box-sizing', 'border-box', 'important');
              anchor.style.setProperty('height', H + 'px', 'important');
            }
          }
        }
      }
    }
  }
  fitFrames();
  setTimeout(fitFrames, 600);
  addEventListener('resize', function () { fitFrames(); }, { passive: true });
})();
(function () {
  'use strict';
  if (window.__gyScroll) { return; }
  window.__gyScroll = 1;
  var doc = document;
  // 取得のときに控えた要素のスクロール位置を戻す（読み込み時に頁の JS が
  // 送っていたサイドバー等が、保存物では先頭に戻ってしまうため）。
  function restore() {
    var list = doc.querySelectorAll('[data-gy-scroll]');
    for (var i = 0; i < list.length; i++) {
      var parts = (list[i].getAttribute('data-gy-scroll') || '').split(',');
      var t = parseInt(parts[0], 10);
      var l = parseInt(parts[1], 10);
      if (!isNaN(t)) { list[i].scrollTop = t; }
      if (!isNaN(l)) { list[i].scrollLeft = l; }
    }
  }
  restore();
  doc.addEventListener('DOMContentLoaded', restore);
  addEventListener('load', restore);
})();
"##;
#[cfg(test)]
mod tests {
    use super::*;

    /// 標準の操作子は、サイト側の再生バーと二重になる。
    /// 配線に失敗してネイティブ操作子へ落ちる場合でも出さないよう、
    /// 判定より前に必ず外していること自体を固定する。
    #[test]
    fn controls_are_stripped_before_the_viewer_decides() {
        let strip = SCRIPT.find("stripAll();").expect("stripAll call");
        let host = SCRIPT
            .find("if (!host) { fallback(); return; }")
            .expect("host check");
        assert!(
            strip < host,
            "controls を外すのが host 判定より後ろにある（二重バーの再発）"
        );
        assert!(SCRIPT.contains("vv.removeAttribute('controls')"));
        assert!(SCRIPT.contains("fixLocalVideos"), "素材化動画の preload=none を外す");
        assert!(SCRIPT.contains("overflowY"), "潰れたクリップ祖先を画像下端まで戻す");
    }

    /// 固定パネルが本文へ重なった状態で保存された頁では、パネルを消さずに
    /// サイト自身の通常時の状態（幅0・切り落とし）へ畳む。動画が無い頁でも
    /// 走らせたいので、video の早期 return より後ろの別 IIFE に置いていることを
    /// 固定する。
    #[test]
    fn layout_guard_survives_the_missing_video_path() {
        let early = SCRIPT.find("if (!v) { return; }").expect("early return");
        let guard = SCRIPT.find("data-gy-layout").expect("layout guard");
        assert!(
            guard > early,
            "レイアウト補正が動画の早期 return より前に置かれている（動画無し頁で効かない）"
        );
        assert!(SCRIPT.matches("(function () {").count() >= 2, "別 IIFE で包む");
        assert!(SCRIPT.contains("backgroundImage !== 'none'"));
        assert!(SCRIPT.contains("'width', '0px'"));
        assert!(SCRIPT.contains("'overflow', 'hidden'"));
        assert!(SCRIPT.contains("data-gy-collapsed"));
        assert!(!SCRIPT.contains("'margin-left'"), "押しのけ方式は子孫パネルで無効なので畳む");
        // 画面外に置かれたパネルは読み込み直後には見えず、スクロールで本文へ乗る。
        // 読み込み時の1回きりだと取り逃すので、スクロール後にも見直すこと。
        assert!(
            SCRIPT.contains("addEventListener('scroll', onScroll"),
            "スクロール後の再判定が無い（画面外から重なるパネルを取り逃す）"
        );
        assert!(
            SCRIPT.contains("function attempt()"),
            "再判定の入口が無い"
        );
    }

    /// 取得した瞬間のウィンドウ幅で焼かれた fixed の left は、配信時の幅が
    /// 変わると取り残される（X の下部バーが 40px 左へずれていた）。
    /// 幅が祖先の箱とほぼ同じ fixed 要素は、その箱の中央へ引き直す。
    #[test]
    fn fixed_boxes_burned_at_capture_time_are_reanchored_to_their_column() {
        assert!(SCRIPT.contains("window.__gyFixed"), "二重実行ガードが無い");
        assert!(SCRIPT.contains("data-gy-anchored"));
        assert!(
            SCRIPT.contains("Math.abs(aw - el.offsetWidth) <= 12"),
            "祖先箱の幅一致で対象を決める"
        );
        assert!(
            SCRIPT.contains("(a.clientWidth - el.offsetWidth) / 2"),
            "箱の中央へ寄せる"
        );
        assert!(
            SCRIPT.contains("st.indexOf('left') >= 0"),
            "inline の left を持つ要素だけ中央寄せを見る"
        );
        // 頁ラッパーの transform は、単位行列でも fixed の包含ブロックを作る。
        // bottom: 0px の下部バーが画面でなく頁の末尾に貼り付くので、
        // 閉じ込められた fixed は画面の下辺へ計算し直し、スクロールでも追随させる。
        assert!(SCRIPT.contains("function trappedBy(el)"), "包含ブロックの判定が無い");
        assert!(SCRIPT.contains("data-gy-pinned"));
        assert!(
            SCRIPT.contains("window.innerHeight - el.offsetHeight - p.off - cbr.top"),
            "画面の下辺からの距離で置き直す"
        );
        // 上辺・右辺に張り付く fixed（右上の常駐ボタン等）も、頁ラッパーの
        // transform に閉じ込められると文書と一緒に流れて消える。包含ブロックが
        // 頁ラッパー自身のときだけ、読み込み時の画面上の高さへ貼り直し続ける。
        assert!(
            SCRIPT.contains("rec.mode = 'top'"),
            "上辺錨の fixed を貼り直す経路が無い"
        );
        assert!(
            SCRIPT.contains("cb === page && cs.top !== 'auto'"),
            "包含ブロックが頁ラッパー自身のときだけ上辺を貼り直す"
        );
        assert!(
            SCRIPT.contains("p.off + p.restTop - cbr.top"),
            "スクロールで箱が動く分を差し引いて画面上の高さを保つ"
        );
        assert!(
            SCRIPT.contains("cs.right !== 'auto'"),
            "右辺錨の横位置も貼り直す"
        );
        assert!(
            SCRIPT.contains("{ passive: true }"),
            "スクロールに追随して置き直す"
        );
    }

    /// .g-page の transform が画面外の fixed（Bootstrap offcanvas）を頁幅へ
    /// 算入させるぶん、横スクロールバーが出る。無条件 clip は広い表・コードの
    /// 横スクロールを殺すので、原因が待機中の fixed/sticky・不可視要素だけの
    /// ときに限って clip を当てる。
    #[test]
    fn offscreen_fixed_children_are_clipped_only_when_nothing_else_overflows() {
        assert!(SCRIPT.contains("window.__gyClip"), "二重実行ガードが無い");
        assert!(SCRIPT.contains("function tucked(p)"), "待機要素の判定が無い");
        assert!(
            SCRIPT.contains("if (!tuckedSubtree(all[i])) { return false; }"),
            "読める中身の溢れでも clip してしまう（横スクロール導線が死ぬ）"
        );
        assert!(
            SCRIPT.contains("page.style.setProperty('overflow-x', 'clip', 'important')"),
            "clip を当てる箇所が無い"
        );
        assert!(SCRIPT.contains("data-gy-clip"), "clip 済みの印が無い");
        assert!(SCRIPT.contains("doc.scrollWidth <= vw + 1"), "溢れの判定が無い");
    }

    /// 頁背景が透明に落ちた頁（!important 宣言が未定義変数で無効化される等）では、
    /// シェル側の白が透けて配色と食い違う。マッチする規則の最後の非 !important
    /// 背景宣言を探針で解決し、頁へ塗る一般則で塞ぐ。
    #[test]
    fn transparent_page_background_is_painted_from_the_last_plain_declaration() {
        assert!(SCRIPT.contains("function paintBackdrop()"), "背景の塗り直しが無い");
        assert!(SCRIPT.contains("function fixCollapsedRoot()"), "潰れた root の矯正が無い");
        assert!(SCRIPT.contains("fixCollapsedRoot();"), "矯正が boot で呼ばれていない");
        assert!(SCRIPT.contains("function anchorChain()"), "高さ100%連鎖の受け皿が無い");
        assert!(SCRIPT.contains("top.getAttribute('aria-hidden') === 'true'"), "aria-hidden のユーティリティ箱を潰れた先頭と誤判定しない");
        assert!(SCRIPT.contains("function fixRootFs()"), "rem 基底の補正が無い");
        assert!(SCRIPT.contains("data-gy-rootfs"), "rem 基底の補正に目印が無い");
        assert!(SCRIPT.contains("data-gy-bgfix"), "塗り直し済みの印が無い");
        assert!(SCRIPT.contains("function spreadBackdrop(color)"), "地色のルートへの拡張が無い");
        assert!(SCRIPT.contains("function revealFrozen()"), "凍結した opacity:0 の戻しが無い");
        assert!(SCRIPT.contains("data-gy-stackfix"), "積み重なった回転子の解消が無い");
        assert!(SCRIPT.contains("data-gy-xhide"), "開いたままの x-show パネルの解消が無い");
        assert!(SCRIPT.contains("data-gy-revealed"), "凍結戻しの目印が無い");
        assert!(SCRIPT.contains("function eagerLazy()"), "配信時の lazy 倒しが無い");
        assert!(
            SCRIPT.contains("r.style.getPropertyPriority(p) !== 'important'"),
            "!important な宣言を解決元にすると無効化された値を拾う"
        );
        assert!(
            SCRIPT.contains("cs.backgroundColor !== 'rgba(0, 0, 0, 0)'"),
            "透明な頁だけに働かせる判定が無い"
        );
    }

    /// 押すと中身が湧くボタン（note.com のカテゴリの矢印など）は、取得の
    /// ときに開いた中身を data-gy-pop として控えてある。配信時はその控えを
    /// 出し入れするだけで、サイトの JS が無くても開く。
    #[test]
    fn menus_that_need_scripts_are_replayed_from_the_capture() {
        assert!(SCRIPT.contains("window.__gyPop"), "二重実行ガードが無い");
        assert!(
            SCRIPT.contains("closest('[data-gy-pop]')"),
            "控えのあるボタンのクリックを拾う"
        );
        assert!(
            SCRIPT.contains("doc.createElement('template')"),
            "文字列から要素を作る（innerHTML 直挿しは script が動き得る）"
        );
        assert!(
            SCRIPT.contains("nm.indexOf('on') === 0"),
            "控えた中身の on* 属性を落とす"
        );
        assert!(
            SCRIPT.contains("doc.querySelector('.g-page') || doc.body"),
            "魚拓の CSS スコープの内側に出す"
        );
        assert!(SCRIPT.contains("popHost.appendChild(el)"), "控えを本文へ差し込む");
        assert!(SCRIPT.contains("ev.keyCode === 27"), "Escape で閉じる");
        // 魚拓本文の中に出すので、ポータル内のリンクは既存の横取りが魚拓化する。
        assert!(SCRIPT.contains("if (!a.closest('.g-page')) { return; }"));
    }
    /// カルーセルの前後送りはサイトの JS が scrollLeft を動かしているので、
    /// 素の魚拓では矢印を押しても帯が動かない。配信時に、文字を持たない
    /// ボタンと横スクロールできる帯の組み合わせだけを汎用に繋ぐ。
    #[test]
    fn carousel_arrows_scroll_the_rail_next_to_them() {
        assert!(SCRIPT.contains("window.__gyCarousel"), "二重実行ガードが無い");
        assert!(
            SCRIPT.contains("rail.scrollBy({ left: step, behavior: 'smooth' })"),
            "帯を送る処理が無い"
        );
        assert!(
            SCRIPT.contains("if (dirOf(labelOf(btn)) !== 0) { return true; }"),
            "『右へ』『左へ』と名の付いた送りは、帯の中に居ても拾う"
        );
        assert!(
            SCRIPT.contains("var nearLeft = cx - q.left <= 90;"),
            "名前の無いアイコンは帯の端に寄っているものだけ送りとみなす"
        );
        assert!(
            SCRIPT.contains("if (txt.length > 0) { return false; }"),
            "文字のあるボタンは触らない"
        );
        assert!(
            SCRIPT.contains("if (dir < 0 && rail.scrollLeft <= 1) { return; }"),
            "端まで来た向きは素通しする"
        );
        assert!(
            SCRIPT.contains("if (btn.closest('[data-gy-pop]')) { return false; }"),
            "取得時に控えたメニューは既存の開閉に任せる"
        );
    }

    /// 配信時の SCRIPT は1本の IIFE の集まりで、1箇所でも閉じ括弧が欠けると
    /// 全体が構文エラーになって全ての機能が黙って死ぬ（実際にカルーセルの
    /// 閉じ `})();` を落として、リンク横取りも原本ボタンも動かなくなった）。
    /// 行頭に置いた IIFE の開始と終了が同数であることを固定する。
    #[test]
    fn every_top_level_iife_in_the_injected_script_is_closed() {
        let mut opens = 0;
        let mut closes = 0;
        for line in SCRIPT.lines() {
            let t = line.trim_end();
            if t == "(function () {" {
                opens += 1;
            } else if t == "})();" {
                closes += 1;
            }
        }
        assert!(opens > 0, "IIFE が見つからない（抽出条件が変わった）");
        assert_eq!(
            opens, closes,
            "行頭の IIFE の開始 {opens} 個に対して終了が {closes} 個（閉じ忘れがあると全機能が沈黙する）"
        );
        assert!(
            SCRIPT.trim_end().ends_with("})();"),
            "最後の IIFE が閉じていない"
        );
    }

    /// 保存した頁のタブは、押しても中身が入れ替わらない（頁の JS は動いていない）。
    /// 取得のうちに控えた状態を、押されたときに差し替える。
    #[test]
    fn dead_tabs_are_swapped_from_the_capture() {
        assert!(SCRIPT.contains("window.__gyTabs"), "タブの差し替えが仕込まれていない");
        assert!(SCRIPT.contains("closest('[data-gy-tabhost]')"), "差し替え先を目印で探す");
        assert!(SCRIPT.contains("data-gy-tabstore"), "控えた中身の置き場を引く");
        assert!(SCRIPT.contains("data-gy-scroll"), "控えたスクロール位置を戻す");
        assert!(SCRIPT.contains("data-gy-tabstate"), "状態番号で中身を選ぶ");
        assert!(
            SCRIPT.contains(r#"doc.querySelector('[data-gy-tabpane="' + key + '"]')"#),
            "持ち上げで器が別の場所へ行っても、器そのものを引いて差し替える"
        );
        assert!(SCRIPT.contains("host.innerHTML = box.innerHTML;"), "中身を差し替える");
        assert!(
            SCRIPT.contains("var oldTabs = dest.querySelectorAll('[role=\"tab\"]')"),
            "差し替え前のタブの並びを控える"
        );
        assert!(
            SCRIPT.contains("newTabs[i2].setAttribute('data-gy-tab', key + ':' + (at >= 0 ? at : i2));"),
            "差し替えで生まれ直したタブにも組と番号を付け直す"
        );
        assert!(
            SCRIPT.contains("width:' + Math.round(r.width) + 'px !important"),
            "持ち上げた層の幅は頁の規則に負けないよう !important で固定する"
        );
        assert!(
            SCRIPT.contains("function tabAt(x, y)"),
            "重なりの下に隠れたタブも、押した座標から拾う"
        );
        assert!(
            SCRIPT.contains("tab = tabAt(ev.clientX, ev.clientY);"),
            "タブ列が器からはみ出していても押せるようにする"
        );
        assert!(
            SCRIPT.contains("if (tab) { ev.preventDefault(); ev.stopPropagation(); }"),
            "座標で拾ったときは、下の要素に押下を渡さない"
        );
        let tabs = SCRIPT.find("window.__gyTabs").unwrap();
        let viewer = SCRIPT.find("window.__gyViewer").unwrap();
        assert!(tabs < viewer, "タブの差し替えは頁の見た目補正より前に置く");
    }
    /// 地図は取得のうちに画像へ焼き付けるので、そのままでは動かない。
    /// 配信時にだけ、ドラッグで移動・ホイールや ± で拡大縮小できるようにする。
    #[test]
    fn a_baked_map_can_be_moved_and_zoomed_after_the_capture() {
        assert!(SCRIPT.contains("window.__gyMap"), "地図の操作が仕込まれていない");
        assert!(SCRIPT.contains("dismissLoaders"), "読み込み中の覆いの残骸を配信時に外す");
        assert!(SCRIPT.contains("seatHeroes"), "全画面ヒーローに重なる次節を下へ逃がす");
        assert!(SCRIPT.contains("cs.opacity === '0'"), "透明な背景をヒーローと誤認しない");
        assert!(SCRIPT.contains("clampVeils"), "頁全体に広がった覆いを1画面分へ戻す");
        assert!(SCRIPT.contains("data-gy-veil-clamped"), "戻した覆いをヒーローと誤認しない");
        assert!(SCRIPT.contains("data-gy-hero-seat"), "入れた空白を二度数えない");
        assert!(SCRIPT.contains("data-gy-hero-seated"), "座らせた節には二度触らない（boot の再実行ループ防止）");
        assert!(SCRIPT.contains("data-gy-loader-off"), "外した覆いを二度触らない");
        assert!(SCRIPT.contains("data-gy-frame"), "埋め込み枠の写し取りを地図と誤認しない");
        assert!(SCRIPT.contains("img[data-gy-frame=\"1\"]"), "写し取った枠の静止画を配信時に寄せる");
        assert!(SCRIPT.contains("img[data-gy-vsrc]"), "実動画の素材参照がある写し取りを動画へ戻す");
        assert!(SCRIPT.contains("v.muted = true"), "自動再生を止められないよう無音で再生する");
        assert!(SCRIPT.contains("'object-fit', 'cover'"), "窓幅に届かない写し取りを覆い尽くす");
        assert!(
            SCRIPT.contains("querySelectorAll('img[src^=\"data:image/\"]')"),
            "焼き付けた絵を目印で探す"
        );
        assert!(
            SCRIPT.contains("'transform-origin', '0 0', 'important'"),
            "important 付きの inline style を上書きする"
        );
        assert!(SCRIPT.contains("setPointerCapture"), "ドラッグを掴む");
        assert!(
            SCRIPT.contains("elementFromPoint(ev.clientX, ev.clientY)"),
            "地図の絵の上だけで横取りする"
        );
        assert!(SCRIPT.contains("dblclick"), "等倍へ戻せない");
        assert!(SCRIPT.contains("ズームイン|拡大|zoom"), "止まった ± を拾う");
        // 焼き付け先が幅 0 の入れ子の中でも、大きさを持つ祖先を枠として採る。
        assert!(SCRIPT.contains("function frameOf(img)"), "枠を祖先から採る");
        assert!(SCRIPT.contains("q.width >= 320 && q.height >= 200"), "枠の大きさの下限");
        assert!(SCRIPT.contains("function place(img, box)"), "絵を枠の直下へ移す");
        assert!(SCRIPT.contains("if (img.parentNode !== box) { box.appendChild(img); }"), "幅 0 の親の中では 100% が 0 になる");
        // 元の URL が分かる頁では、焼き付け画像ではなく純正の埋め込み地図を出す。
        assert!(SCRIPT.contains("function embedUrl()"), "埋め込みの URL を組み立てる");
        assert!(SCRIPT.contains("'https://www.google.com/maps?q='"), "純正の埋め込み先");
        assert!(SCRIPT.contains("&hl=ja&output=embed"), "embed の指定を落とさない");
        assert!(SCRIPT.contains(r"/\/maps\/place\/"), "場所の名前を URL から読む");
        assert!(SCRIPT.contains("function live(img, box)"), "埋め込みへ差し替える");
        assert!(SCRIPT.contains("f.contentWindow.length"), "描けたかを実際に確かめる");
        assert!(SCRIPT.contains("data-gy-baked"), "同じ絵を二度張り替えない");
        assert!(
            SCRIPT.contains("function lift()"),
            "埋め込みを頁の残り物より前面へ持ち上げる"
        );
        assert!(
            SCRIPT.contains("z-index:2147480000"),
            "地図の上に残った操作用 UI に覆われない"
        );
        assert!(
            SCRIPT.contains("if (n > 0) { lift(); return; }"),
            "描けたと確かめてから持ち上げる"
        );
        assert!(
            SCRIPT.contains("function liftContent(rb)"),
            "地図の上に元から重なっていた内容層も一緒に持ち上げる"
        );
        assert!(
            SCRIPT.contains("z-index:2147480001"),
            "内容層は地図より上に置く"
        );
        assert!(
            SCRIPT.contains("el.contains(box) || box.contains(el)"),
            "地図の枠を内包する入れ物は持ち上げない"
        );
        assert!(
            SCRIPT.contains("data-gy-lift-off"),
            "窓の大きさが変わっても内容層を地図の枠に合わせ直す"
        );
        assert!(
            SCRIPT.contains("while (a && a !== doc.body)"),
            "持ち上げで失う祖先のクラスを写す"
        );
        assert!(
            SCRIPT.contains("el.className = ((el.className || '') + anc).trim();"),
            "頁スコープの CSS が外れないようにする"
        );
        let tabs = SCRIPT.find("window.__gyTabs").unwrap();
        let map = SCRIPT.find("window.__gyMap").unwrap();
        let viewer = SCRIPT.find("window.__gyViewer").unwrap();
        assert!(tabs < map && map < viewer, "地図の操作は見た目補正より前に置く");
    }

    /// 外部リンクを踏んだら、本物のサイトへは飛ばずにその場で魚拓を取り、
    /// 取れた魚拓へ移る。動画が無い頁でも効かせたいので、video の早期 return
    /// より前に置いていることを固定する。
    #[test]
    fn external_links_are_archived_instead_of_followed() {
        let early = SCRIPT.find("if (!v) { return; }").expect("early return");
        let link = SCRIPT.find("window.__gyLinks").expect("link guard");
        assert!(
            link < early,
            "リンク横取りが動画の早期 return より後ろにある（動画の無い頁で効かない）"
        );
        assert!(SCRIPT.contains("'/api/v1/archives'"), "取得 API を叩く");
        assert!(SCRIPT.contains("mode: 'snapshot'"), "既定の取得方式で取る");
        assert!(SCRIPT.contains("location.replace('/a/' +"), "取れた魚拓へ移る");
        assert!(SCRIPT.contains("ev.preventDefault();"), "本物へ飛ばせない");
        // 自前の配信元（同じ origin）と断片移動は横取りしない。魚拓内の移動を壊さない。
        assert!(SCRIPT.contains("u.origin === location.origin"));
        assert!(SCRIPT.contains("data-gy-link-wait"), "取得中の案内を出す");
        assert!(SCRIPT.contains("auxclick"), "中クリック・修飾クリックも拾う");
        // 自前のヘッダにある「原本」（元サイトへ飛ぶリンク）まで魚拓化すると、
        // 原本を見たいのに新しい魚拓ができてしまう。横取りは魚拓本文の中だけ。
        assert!(
            SCRIPT.contains("if (!a.closest('.g-page')) { return; }"),
            "自前 UI のリンク（原本）まで横取りしている"
        );
        // 自前ヘッダの URL 欄は、魚拓頁では CSP の form-action 'none' で素の送信が止まる。
        // 送信だけを横取りして同じ取得経路へ流す（本文のフォームには触らない）。
        assert!(
            SCRIPT.contains("classList.contains('g-quick')"),
            "ヘッダの URL 欄の送信を拾っていない"
        );
        assert!(
            SCRIPT.contains("doc.addEventListener('submit', quickSubmit, true)"),
            "送信の横取りを登録していない"
        );
        assert!(
            SCRIPT.contains("'この URL の魚拓を取っています…'"),
            "URL 欄からの取得に専用の案内を出していない"
        );
    }

    /// 補助スクリプトを動かすために緩めるのは script-src と connect-src だけ。
    /// 外部への通信は塞いだまま（connect-src 'self'）であることを固定する。
    #[test]
    fn csp_relaxes_script_and_same_origin_connect_only() {
        let base = "default-src 'none'; img-src 'self' data:; script-src 'none'; connect-src 'none'; frame-src 'none'";
        let got = csp(base, "abc123");
        assert!(got.contains("script-src 'nonce-abc123'"), "{got}");
        assert!(!got.contains("script-src 'none'"), "{got}");
        assert!(got.contains("connect-src 'self'"), "{got}");
        assert!(!got.contains("connect-src 'none'"), "{got}");
        assert!(got.contains("default-src 'none'"), "{got}");
        assert!(got.contains("img-src 'self' data:"), "{got}");
        assert!(got.contains("frame-src 'none'"), "{got}");
        assert_eq!(csp(base, ""), base);
    }

    #[test]
    fn script_is_injected_once_right_before_body_end() {
        let mut html = String::from("<html><body><p>x</p></body></html>");
        assert!(inject(&mut html, "n1"));
        assert!(!inject(&mut html, "n2"));
        assert_eq!(html.matches(MARK).count(), 1, "{html}");
        assert!(html.ends_with("</script></body></html>"), "{html}");
        assert!(html.contains("nonce=\"n1\""), "{html}");
    }
}


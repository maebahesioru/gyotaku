// 魚拓サーバの所在。別ホストに置く場合はここを書き換える。
const SERVER = "http://127.0.0.1:8099";

// 押したタブの描画済み HTML と、その頁に届く cookie を集めてサーバへ送る。
// cookie は素材の取得にその場限りで使われ、サーバには保存されない。
chrome.action.onClicked.addListener(async (tab) => {
  if (!tab.id) return;
  try {
    const [{ result: html }] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: () => document.documentElement.outerHTML,
    });
    const cookies = await chrome.cookies.getAll({ url: tab.url });
    const res = await fetch(SERVER + "/api/v1/capture", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        url: tab.url,
        html,
        cookies: cookies.map((c) => ({ name: c.name, value: c.value, domain: c.domain })),
      }),
    });
    const body = await res.json().catch(() => ({}));
    if (!res.ok || !body.archive_url) throw new Error(body.message || ("HTTP " + res.status));
    await chrome.tabs.create({ url: body.archive_url });
  } catch (e) {
    console.error("[webfossil capture]", e);
  }
});

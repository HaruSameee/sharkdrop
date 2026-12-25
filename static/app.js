"use strict";

const $ = (selector) => document.querySelector(selector);

let toastTimer;
function toast(text) {
  $("#toast").textContent = text;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => ($("#toast").textContent = ""), 3500);
}

async function api(method, path, body) {
  const res = await fetch(path, {
    method,
    headers: body ? { "Content-Type": "application/json" } : {},
    body: body && JSON.stringify(body),
  });
  if (res.redirected) throw Object.assign(new Error("ログインし直してください"), { status: 401 });
  const data = res.status === 204 ? {} : await res.json().catch(() => ({}));
  if (!res.ok) throw Object.assign(new Error(data.error || `エラー (${res.status})`), { status: res.status });
  return data;
}

document.addEventListener("click", async (event) => {
  const button = event.target.closest("button");
  if (!button) return;
  try {
    if (button.dataset.copy) {
      await navigator.clipboard.writeText(button.dataset.copy);
      toast("コピーしました");
    } else if (button.dataset.delete) {
      const card = button.closest(".card");
      if (!confirm(`「${card.querySelector(".name").textContent}」を消しますか？\n元には戻せません。`)) return;
      button.disabled = true;
      await api("DELETE", `/api/files/${button.dataset.delete}`);
      card.remove();
      toast("消しました");
    } else if ("key" in button.dataset) {
      if (button.dataset.has && !confirm("前の設定ファイルと APIキーは使えなくなります。作り直しますか？")) return;
      const made = await api("POST", "/api/key");
      button.dataset.has = "1";
      reveal($("#key"), made.key);
      const link = document.createElement("a");
      link.href = URL.createObjectURL(new Blob([JSON.stringify(made.sxcu, null, 2)]));
      link.download = made.file;
      link.click();
    } else if ("pick" in button.dataset) {
      $("#pick").click();
    }
  } catch (error) {
    button.disabled = false;
    toast(error.message);
  }
});

function reveal(box, text) {
  box.querySelector("code").textContent = text;
  box.querySelector("button").dataset.copy = text;
  box.hidden = false;
}

$("#invite")?.addEventListener("submit", async (event) => {
  event.preventDefault();
  try {
    const { url } = await api("POST", "/api/invites", { note: event.target.note.value });
    reveal($("#invited"), url);
    event.target.reset();
  } catch (error) {
    toast(error.message);
  }
});

// ---- uploading ----

const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

// fetch() cannot report upload progress, so chunks go through XHR.
function putChunk(url, blob, onProgress) {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open("PUT", url);
    xhr.responseType = "json";
    xhr.upload.onprogress = (e) => onProgress(e.loaded);
    xhr.onerror = () => reject(new Error("通信が切れました"));
    xhr.onload = () =>
      xhr.status === 200
        ? resolve(xhr.response)
        : reject(Object.assign(new Error(xhr.response?.error || `エラー (${xhr.status})`), { status: xhr.status }));
    xhr.send(blob);
  });
}

// Worth another try: no answer at all, a conflict, or trouble on the way.
const passing = (error) => !error.status || error.status === 409 || error.status === 429 || error.status >= 520 || [502, 503, 504].includes(error.status);

async function retrying(work) {
  for (let attempt = 0; ; attempt++) {
    try {
      return await work();
    } catch (error) {
      if (attempt >= 7 || !passing(error)) throw error;
      await sleep(Math.min(1000 * 2 ** attempt, 30000));
    }
  }
}

async function send(file, onProgress) {
  let state = await api("POST", "/api/uploads", { name: file.name || "file", size: file.size });
  const path = `/api/uploads/${state.id}`;
  try {
    while (state.received < file.size) {
      state = await retrying(async () => {
        // After a break the server says how far it really got.
        const { received, chunk } = await api("GET", path);
        if (received >= file.size) return { received, chunk };
        return putChunk(`${path}?offset=${received}`, file.slice(received, received + chunk), (sent) =>
          onProgress(received + sent),
        );
      });
    }
    return await api("POST", `${path}/finish`);
  } catch (error) {
    api("DELETE", path).catch(() => {});
    throw error;
  }
}

const waiting = [];
let working = false;

async function work() {
  if (working) return;
  working = true;
  let uploaded = 0;
  for (let job; (job = waiting.shift()); ) {
    const { file, row } = job;
    const progress = row.querySelector("progress");
    const state = row.querySelector(".state");
    try {
      const done = await send(file, (sent) => {
        progress.value = sent / file.size;
        state.textContent = `${Math.floor((sent / file.size) * 100)}%`;
      });
      progress.remove();
      // The file now shows in the list below; only a warning is worth keeping.
      if (done.warning) state.textContent = done.warning;
      else row.remove();
      uploaded++;
    } catch (error) {
      progress.remove();
      state.textContent = error.message;
      state.classList.add("bad");
    }
  }
  working = false;
  if (uploaded) {
    await refresh();
    toast(`${uploaded}個のファイルを上げました`);
  }
}

async function refresh() {
  const res = await fetch(location.href);
  const page = new DOMParser().parseFromString(await res.text(), "text/html");
  for (const selector of ["#files", ".usage"]) {
    const fresh = page.querySelector(selector);
    if (fresh) $(selector).replaceWith(fresh);
  }
  if ($("#files").children.length) $(".empty")?.remove();
}

function add(files) {
  for (const file of files) {
    const row = document.createElement("li");
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = file.name || "貼り付けた画像";
    const state = document.createElement("span");
    state.className = "state muted";
    state.textContent = "待機中";
    const progress = document.createElement("progress");
    progress.value = 0;
    row.append(name, progress, state);
    $("#queue").append(row);
    waiting.push({ file, row });
  }
  work();
}

const drop = $("#drop");
if (drop) {
  $("#pick").addEventListener("change", (event) => {
    add([...event.target.files]);
    event.target.value = "";
  });
  addEventListener("dragover", (event) => {
    event.preventDefault();
    drop.classList.add("over");
  });
  addEventListener("dragleave", (event) => {
    if (!event.relatedTarget) drop.classList.remove("over");
  });
  addEventListener("drop", (event) => {
    event.preventDefault();
    drop.classList.remove("over");
    add([...event.dataTransfer.files]);
  });
  addEventListener("paste", (event) => add([...event.clipboardData.files]));
  addEventListener("beforeunload", (event) => {
    if (working) event.preventDefault();
  });
}

// ---- embed preview ----

const embed = $("#embed");
if (embed) {
  const preview = $("#preview");
  const now = new Date();
  const two = (n) => String(n).padStart(2, "0");
  const sample = {
    "{name}": "screenshot.png",
    "{size}": "1.2 MB",
    "{date}": `${now.getFullYear()}/${two(now.getMonth() + 1)}/${two(now.getDate())} ${two(now.getHours())}:${two(now.getMinutes())}`,
    "{user}": preview.dataset.user,
    "{dims}": "1920×1080",
  };
  const draw = () => {
    for (const field of ["site", "author", "title", "desc"]) {
      preview.querySelector(`.${field}`).textContent = embed[field].value
        .replace(/\{(name|size|date|user|dims)\}/g, (key) => sample[key])
        .trim();
    }
    preview.classList.toggle("off", !embed.enabled.checked);
    preview.style.borderLeftColor = embed.enabled.checked ? embed.color.value : "";
    embed.color.disabled = false;
  };
  embed.addEventListener("input", draw);
  draw();
}

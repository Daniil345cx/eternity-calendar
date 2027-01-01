/*! SPDX-License-Identifier: AGPL-3.0-only */

const source = await Deno.readTextFile(new URL("./app.js", import.meta.url));
const loader = source.slice(source.indexOf("async function fetchCommentsPage"), source.indexOf("\nfunction renderAccount"));

function createLoader(pages, customFetch) {
  const requests = [];
  const fetch = async (url) => {
    requests.push(url);
    const page = customFetch ? await customFetch(url) : pages.shift();
    if (!page) throw new Error("unexpected request");
    return { ok: true, json: async () => page };
  };
  const app = new Function("fetch", `
    let commentsCache = [], localComments = [], commentsCursor = null, commentsPages = 0;
    let commentsLatestCursor = null, commentsDiscoveryBusy = false;
    let commentsBusy = false, commentsRefreshPending = false, commentsIncludeNewPending = false;
    const language = "en", translations = { en: { loadCommentsFailed: "failed" } };
    const elements = {}; const $ = (id) => elements[id] ||= {};
    function renderComments() {}
    ${loader}
    return { updateComments, loadMoreComments, discoverComments, state: () => ({ commentsCache, localComments, commentsCursor, commentsLatestCursor, commentsPages }), elements, addLocal: (comment) => localComments.push(comment) };
  `)(fetch);
  app.requests = requests;
  return app;
}

Deno.test("comments paginate, deduplicate and refresh loaded pages", async () => {
  const app = createLoader([
    { comments: [{ id: 1 }, { id: 2 }], next_cursor: "a&b", latest_cursor: "3" },
    { comments: [{ id: 2 }, { id: 3, parent_id: 1 }], next_cursor: null },
    { comments: [{ id: 1, upvotes: 1 }, { id: 2 }], next_cursor: "next" },
    { comments: [{ id: 3, parent_id: 1 }], next_cursor: null },
  ]);
  await app.updateComments();
  await app.loadMoreComments();
  if (app.requests[1] !== "/api/comments?cursor=a%26b") throw new Error("cursor was not encoded");
  if (app.state().commentsCache.map((c) => c.id).join() !== "1,2,3") throw new Error("pagination lost or duplicated comments");
  await app.updateComments();
  if (app.state().commentsCache[0].upvotes !== 1 || app.state().commentsPages !== 2) throw new Error("refresh lost loaded pages");
  await app.loadMoreComments();
});

Deno.test("failed next page preserves comments and cursor", async () => {
  const app = createLoader([{ comments: [{ id: 1 }], next_cursor: "next", latest_cursor: "1" }]);
  await app.updateComments();
  await app.loadMoreComments();
  if (app.state().commentsCache.length !== 1 || app.state().commentsCursor !== "next" || app.elements["comment-status"].textContent !== "failed") throw new Error("failed page discarded state");
});

Deno.test("discovery advances one bounded page without changing historical cursor", async () => {
  const app = createLoader([
    { comments: [{ id: 1 }], next_cursor: "history", latest_cursor: "10&0" },
    { comments: [{ id: 11 }, { id: 12 }, { id: 12 }], next_cursor: "unused", latest_cursor: "12" },
    { comments: [{ id: 13 }], next_cursor: null, latest_cursor: "13" },
  ]);
  await app.updateComments();
  app.addLocal({ id: 11 });
  await app.discoverComments();
  if (app.requests[1] !== "/api/comments?after=10%260" || app.requests.length !== 2) throw Error("discovery request was not bounded or encoded");
  if (app.state().localComments.map((c) => c.id).join() !== "11,12" || app.state().commentsCursor !== "history") throw Error("discovery duplicated comments or changed history");
  await app.discoverComments();
  if (app.requests[2] !== "/api/comments?after=12" || app.state().commentsLatestCursor !== "13") throw Error("discovery cursor did not advance");
});

Deno.test("empty initial watermark and failed discovery remain retryable", async () => {
  const app = createLoader([
    { comments: [], next_cursor: null, latest_cursor: "0" },
    null,
    { comments: [{ id: 1 }], next_cursor: null, latest_cursor: "1" },
  ]);
  await app.updateComments();
  await app.discoverComments();
  if (app.state().commentsLatestCursor !== "0") throw Error("failure advanced watermark");
  await app.discoverComments();
  if (app.requests[2] !== "/api/comments?after=0" || app.state().localComments[0].id !== 1) throw Error("empty snapshot did not discover first comment");
});

Deno.test("discovery racing a historical page preserves both and deduplicates", async () => {
  let release;
  const wait = new Promise((resolve) => { release = resolve; });
  const app = createLoader([], async (url) => {
    if (url === "/api/comments") return { comments: [{ id: 1 }], next_cursor: "old", latest_cursor: "5" };
    if (url.includes("cursor=")) { await wait; return { comments: [{ id: 2 }, { id: 6 }], next_cursor: null }; }
    return { comments: [{ id: 6 }, { id: 7 }], next_cursor: null, latest_cursor: "7" };
  });
  await app.updateComments();
  const loading = app.loadMoreComments();
  await app.discoverComments();
  release();
  await loading;
  const state = app.state();
  const visible = new Set([...state.commentsCache, ...state.localComments].map((c) => c.id));
  if ([...visible].join() !== "1,2,6,7" || state.commentsCursor !== null || state.commentsLatestCursor !== "7") throw Error("racing requests lost comments or cursors");
});

Deno.test("overlapping polls do not issue duplicate requests or lose posted comments", async () => {
  let release;
  const wait = new Promise((resolve) => { release = resolve; });
  const app = createLoader([], async (url) => {
    if (url === "/api/comments") return { comments: [], next_cursor: null, latest_cursor: "0" };
    await wait;
    return { comments: [{ id: 1 }, { id: 2 }], next_cursor: null, latest_cursor: "2" };
  });
  await app.updateComments();
  const pending = app.discoverComments();
  await app.discoverComments();
  app.addLocal({ id: 1 });
  release();
  await pending;
  if (app.requests.length !== 2 || app.state().localComments.map((c) => c.id).join() !== "1,2") throw Error("overlapping poll duplicated request or comments");
});

Deno.test("comment posting rechecks identity and fails closed on account errors", async () => {
  const postSource = source.slice(source.indexOf("async function postComment"), source.indexOf('\n$("comment-form").addEventListener'));
  const makePost = new Function("fetch", `
    let account = "alice";
    async function updateAccount() { const response = await fetch('/api/account'); if (!response.ok) throw Error('unavailable'); account = (await response.json()).nickname; }
    ${postSource}
    return postComment;
  `);
  for (const nickname of [null, "bob"]) {
    const calls = [];
    const post = makePost(async (url) => { calls.push(url); return { ok: true, json: async () => ({ nickname }) }; });
    try { await post({ message: "hello" }); throw Error("accepted changed account"); } catch (error) { if (error.message !== "account changed") throw error; }
    if (calls.length !== 1) throw Error("posted under changed account");
  }
  const calls = [];
  const post = makePost(async (url) => { calls.push(url); throw Error("offline"); });
  try { await post({ message: "hello" }); throw Error("accepted offline account"); } catch (error) { if (error.message !== "offline") throw error; }
  if (calls.length !== 1) throw Error("posted while account unavailable");
});

Deno.test("posts and replies send explicit identity and handle server identity changes", async () => {
  const postSource = source.slice(source.indexOf("async function postComment"), source.indexOf('\n$("comment-form").addEventListener'));
  for (const nickname of [null, "alice"]) {
    for (const parent_id of [null, "parent"]) {
      const requests = [];
      const fetch = async (url, options) => {
        requests.push({ url, options });
        return { ok: true, status: 201 };
      };
      const post = new Function("fetch", "nickname", `
        let account = nickname;
        async function updateAccount() {}
        ${postSource}
        return postComment;
      `)(fetch, nickname);
      await post({ parent_id, message: "hello", expected_nickname: "incorrect" });
      const payload = JSON.parse(requests[0].options.body);
      if (payload.expected_nickname !== nickname || payload.parent_id !== parent_id) throw Error("incorrect expected identity");
    }
  }
  const makePost = new Function("fetch", `
    let account = "alice", updates = 0;
    async function updateAccount() { updates++; }
    ${postSource}
    return { postComment, updates: () => updates };
  `);
  const app = makePost(async () => ({ status: 401, json: async () => ({ error: "account_changed" }) }));
  try { await app.postComment({ message: "hello" }); throw Error("accepted changed account"); }
  catch (error) { if (error.message !== "account changed") throw error; }
  if (app.updates() !== 2) throw Error("account display was not refreshed after rejection");
});

Deno.test("comment spam rejection preserves the server message", async () => {
  const postSource = source.slice(source.indexOf("async function postComment"), source.indexOf('\n$("comment-form").addEventListener'));
  const expected = "Извините, фильтры вечности посчитали данный комментарий спамом, т.к. у него крайне низкая энтропия";
  const post = new Function("fetch", `
    let account = null;
    async function updateAccount() {}
    ${postSource}
    return postComment;
  `)(async (url) => url === "/api/account"
    ? { ok: true, json: async () => ({ nickname: null }) }
    : { ok: false, status: 400, json: async () => ({ error: expected }) });
  try {
    await post({ message: "repetitive" });
    throw Error("accepted spam comment");
  } catch (error) {
    if (error.message !== expected) throw error;
  }
});

Deno.test("vote uses server counts and leaves state untouched on invalid responses", async () => {
  const voteSource = source.slice(source.indexOf("async function submitCommentVote"), source.indexOf("\nfunction renderComments"));
  const stored = new Map();
  let result = { ok: true, upvotes: 7, downvotes: 4, direction: -1 };
  const vote = new Function("fetch", "localStorage", `
    const voterKey = "voter";
    ${voteSource}
    return submitCommentVote;
  `)(async () => ({ ok: true, json: async () => result }), { setItem: (key, value) => stored.set(key, value) });
  const comment = { id: "c", upvotes: 200, downvotes: 0 };
  await vote(comment, -1);
  if (comment.upvotes !== 7 || comment.downvotes !== 4 || stored.get("eternity-vote:c") !== "-1") throw Error("server vote counts ignored");
  result = { ok: true, upvotes: -1, downvotes: 3, direction: 1 };
  try { await vote(comment, 1); throw Error("accepted invalid result"); }
  catch (error) { if (error.message !== "invalid vote response") throw error; }
  if (comment.upvotes !== 7 || comment.downvotes !== 4 || stored.get("eternity-vote:c") !== "-1") throw Error("invalid vote changed state");
});

Deno.test("rendering uses iterative indexed traversal and votes do not reload history", () => {
  const render = source.slice(source.indexOf("function renderComments()"), source.indexOf("\nfunction addPostedComment"));
  if (!render.includes("const byId = new Map") || !render.includes("while (stack.length)")) throw Error("render traversal is not indexed and iterative");
  if (render.includes("await updateComments()")) throw Error("voting reloads comment history");
  if (!render.includes('textarea.addEventListener("input", () => textarea.setCustomValidity(""))') || !render.includes("finally { submit.disabled = false; }")) throw Error("reply retry handling missing");
  if (!render.includes('submit.addEventListener("click", () => textarea.setCustomValidity(""))')) throw Error("unchanged reply cannot be retried");
  if (!render.includes('comment.parent_id && byId.has(comment.parent_id) ? comment.parent_id : ""')) throw Error("unloaded parent hides new reply");
});

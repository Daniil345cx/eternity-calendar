/*! SPDX-License-Identifier: AGPL-3.0-only */

const source = await Deno.readTextFile(new URL("./app.js", import.meta.url));
const loader = source.slice(source.indexOf("async function fetchCommentsPage"), source.indexOf("\nfunction renderAccount"));

function createLoader(pages) {
  const requests = [];
  const fetch = async (url) => {
    requests.push(url);
    const page = pages.shift();
    if (!page) throw new Error("unexpected request");
    return { ok: true, json: async () => page };
  };
  const app = new Function("fetch", `
    let commentsCache = [], localComments = [], commentsCursor = null, commentsPages = 0;
    let commentsBusy = false, commentsRefreshPending = false, commentsIncludeNewPending = false;
    const language = "en", translations = { en: { loadCommentsFailed: "failed" } };
    const elements = {}; const $ = (id) => elements[id] ||= {};
    function renderComments() {}
    ${loader}
    return { updateComments, loadMoreComments, state: () => ({ commentsCache, commentsCursor, commentsPages }), elements };
  `)(fetch);
  app.requests = requests;
  return app;
}

Deno.test("comments paginate, deduplicate and refresh loaded pages", async () => {
  const app = createLoader([
    { comments: [{ id: 1 }, { id: 2 }], next_cursor: "a&b" },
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
  const app = createLoader([{ comments: [{ id: 1 }], next_cursor: "next" }]);
  await app.updateComments();
  await app.loadMoreComments();
  if (app.state().commentsCache.length !== 1 || app.state().commentsCursor !== "next" || app.elements["comment-status"].textContent !== "failed") throw new Error("failed page discarded state");
});

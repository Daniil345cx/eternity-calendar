/*! SPDX-License-Identifier: AGPL-3.0-only */

const source = await Deno.readTextFile(new URL("./app.js", import.meta.url));
const html = await Deno.readTextFile(new URL("./index.html", import.meta.url));
const validation = source.slice(source.indexOf("function validNewPassword"), source.indexOf('\n$("account-dialog").querySelector'));

function accountForm(mode, password, newPassword = "") {
  const elements = {
    "account-password": { value: password },
    "new-password": { value: newPassword },
    "account-nickname": { value: "test" },
    "account-status": {},
    "account-form": { addEventListener(_type, handler) { this.submit = handler; } },
  };
  const requests = [];
  const fetch = async (url, options) => {
    requests.push({ url, payload: JSON.parse(options.body) });
    return { ok: false, status: 400 };
  };
  new Function("$", "fetch", "accountMode", "translations", "language", validation)(
    (id) => elements[id], fetch, mode,
    { en: { passwordPolicy: "policy", registrationError: "registration", wrongLogin: "login", wrongCurrentPassword: "current", wrongDeletePassword: "delete", accountError: "error" } }, "en",
  );
  return { elements, requests, submit: () => elements["account-form"].submit({ preventDefault() {} }) };
}

Deno.test("new passwords enforce ASCII and length boundaries", async () => {
  for (const password of ["a".repeat(9), "a".repeat(129), "a".repeat(9) + "é", "a".repeat(9) + "😀", ""]) {
    for (const mode of ["register", "password"]) {
      const form = accountForm(mode, mode === "register" ? password : "a".repeat(10), password);
      await form.submit();
      if (form.requests.length || form.elements["account-status"].textContent !== "policy") throw new Error(`accepted invalid ${mode} password`);
    }
  }
  for (const password of ["a".repeat(10), "a".repeat(128)]) {
    for (const mode of ["register", "password"]) {
      const form = accountForm(mode, mode === "register" ? password : "a".repeat(10), password);
      await form.submit();
      if (form.requests.length !== 1) throw new Error(`rejected valid ${mode} password`);
    }
  }
});

Deno.test("all account modes reject passwords outside policy", async () => {
  const legacy = "пароль".repeat(50);
  for (const mode of ["login", "delete", "password"]) {
    const form = accountForm(mode, legacy, "a".repeat(10));
    await form.submit();
    if (form.requests.length || form.elements["account-status"].textContent !== "policy") throw new Error(`invalid password accepted in ${mode}`);
  }
  const input = html.match(/<input id="account-password"[^>]*>/)?.[0];
  if (!input || !input.includes('maxlength="128"')) throw new Error("password input missing length limit");
});

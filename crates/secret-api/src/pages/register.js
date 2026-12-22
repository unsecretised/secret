"use strict";

const $ = (id) => document.getElementById(id);

const toBytes = (text) =>
  Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
const toText = (buffer) =>
  btoa(String.fromCharCode(...new Uint8Array(buffer)))
    .replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

let setupNeeded = false;
let recovering = false;

function show(text, isError) {
  $("message").textContent = text;
  $("message").className = isError ? "error" : "";
  $("message").hidden = !text;
}

async function post(path, body) {
  const response = await fetch(path, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(body),
  });
  const result = await response.json();
  if (!response.ok) {
    const text = result.error.message.replaceAll("`", "");
    throw new Error(text[0].toUpperCase() + text.slice(1) + (text.endsWith(".") ? "" : "."));
  }
  return result;
}

async function createPasskey(options) {
  const publicKey = options.publicKey;
  publicKey.challenge = toBytes(publicKey.challenge);
  publicKey.user.id = toBytes(publicKey.user.id);
  for (const known of publicKey.excludeCredentials || []) known.id = toBytes(known.id);
  let created;
  try {
    created = await navigator.credentials.create({ publicKey });
  } catch (error) {
    if (error.name === "NotAllowedError") throw new Error("No passkey was created. Try again when you're ready.");
    if (error.name === "InvalidStateError") throw new Error("This device already has a passkey for your account.");
    if (error.name === "SecurityError") throw new Error("Passkeys don't work at this address. Check the server's public URL and passkey domain.");
    throw error;
  }
  return {
    id: created.id,
    rawId: toText(created.rawId),
    type: created.type,
    response: {
      attestationObject: toText(created.response.attestationObject),
      clientDataJSON: toText(created.response.clientDataJSON),
    },
  };
}

function render() {
  $("title").textContent = recovering ? "Get back into your account" : "Create your account";
  $("intro").textContent = recovering
    ? "Use a recovery code to add a new passkey. This signs you out everywhere else."
    : "You'll sign in with a passkey, so there is no password to remember.";
  $("name-field").hidden = recovering;
  $("code-field").hidden = !recovering && !setupNeeded;
  $("code").required = recovering || setupNeeded;
  $("code-label").textContent = recovering ? "Recovery code" : "Setup code";
  $("code-help").textContent = recovering
    ? "One of the codes you saved, or one from an admin."
    : "Shown when you ran secret onboard. The first account becomes the admin.";
  $("switch-button").textContent = recovering ? "Create a new account instead" : "Use a recovery code instead";
  $("switch").hidden = setupNeeded;
}

function finish(result) {
  $("form").hidden = $("switch").hidden = $("intro").hidden = true;
  show("");
  const active = recovering || result.user.status === "active";
  $("title").textContent = active ? "You're all set" : "Waiting for approval";
  $("outcome").textContent = active
    ? `Your passkey is ready. Sign in as ${result.user.handle} in a Secret app.`
    : "An admin needs to approve your account before you can sign in.";
  if (result.recovery_codes) {
    $("codes").textContent = result.recovery_codes.join("\n");
    $("codes-block").hidden = false;
  }
  $("done").hidden = false;
}

$("form").addEventListener("submit", async (event) => {
  event.preventDefault();
  show("");
  $("submit").disabled = true;
  try {
    const handle = $("handle").value;
    const kind = recovering ? "recovery" : "sign-up";
    const request = recovering
      ? { handle, recovery_code: $("code").value }
      : { handle, display_name: $("name").value || null, setup_code: $("code").value || null };
    const { ceremony_id, options } = await post(`/v1/auth/${kind}/start`, request);
    const credential = await createPasskey(options);
    finish(await post(`/v1/auth/${kind}/finish`, { ceremony_id, credential }));
  } catch (error) {
    show(error instanceof TypeError ? "Couldn't reach the server. Try again." : error.message, true);
  } finally {
    $("submit").disabled = false;
  }
});

$("switch-button").addEventListener("click", () => {
  recovering = !recovering;
  $("code").value = "";
  show("");
  render();
});

$("copy").addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText($("codes").textContent);
    $("copy").textContent = "Copied";
  } catch {
    getSelection().selectAllChildren($("codes"));
    $("copy").textContent = "Press Copy on your keyboard";
  }
});

(async () => {
  if (!window.PublicKeyCredential) {
    show("Passkeys need a current browser and a secure (https) address.", true);
    return;
  }
  try {
    const response = await fetch("/v1/auth/info");
    if (!response.ok) throw new Error();
    const info = await response.json();
    setupNeeded = info.setup_needed;
    // After the #, so the code never reaches a server log.
    const code = new URLSearchParams(location.hash.slice(1)).get("code");
    if (code && setupNeeded) $("code").value = code;
    history.replaceState(null, "", location.pathname);
    if (!setupNeeded && !info.sign_ups_open) recovering = true;
    render();
    if (!setupNeeded && !info.sign_ups_open) $("switch").hidden = true;
    $("form").hidden = false;
  } catch {
    show("Couldn't reach the server. Reload the page to try again.", true);
  }
})();

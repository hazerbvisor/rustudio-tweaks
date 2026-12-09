# ChatGPT plan provider for AI Assistant

This native preview adds a provider to the existing AI Assistant. It does not
embed the Codex executable, require an API key, or connect an external MCP relay.
The panel continues to use Rustudio's existing Plan/Agent tools and approvals.
The usual Roblox and API-key providers are unchanged.

1. Open **AI Assistant → … → Accounts & API keys → Continue with ChatGPT**.
2. Complete the OpenAI authorization in the browser, then return to Rustudio.
3. Choose **Use ChatGPT**. The existing model dropdown lists the signed-in
   account's eligible models. Select a model if needed.
   **Effort** is next to the model picker, or inside it on narrow screens. Auto
   uses the model default. Rustudio remembers choices separately per model and
   does not send effort levels the current model does not list or document.
   Ultra is not assumed to be available.
4. In a new, blank place, ask Agent mode to create one anchored yellow Part.
   Review the edit, confirm it, and use Undo to verify the usual editor workflow.

This uses the official [open-source sign-in
flow](https://developers.openai.com/siwc/token-sharing-open-source/sign-in).
The browser returns to a short-lived listener bound to the same device's
loopback address. No external port forwarding is needed. The app validates the
OAuth state, PKCE exchange, and signed ID token; requires the ChatGPT plan
permission; and keeps one active account in a separate local mode-0600 file.
Removing the account clears the local file. To revoke access at the service,
disconnect the registration in ChatGPT settings as well.

The model request sends relevant editor context and tool results to OpenAI,
uses the user's ChatGPT plan, and requests no server-side response storage.
Only fully completed tool calls are forwarded. Authentication browser return,
model availability, and a live Agent turn should be tested on iPad hardware
before distributing an IPA. Browser/WASM and Windows sign-in are not in this
patch. The Apple package still needs normal signing.

# 0006: Core tools

Date: 2026-12-22

| Choice | Reason |
|---|---|
| Documents are read and edited in a separate, limited process (`secret document`) | A harmful file can crash or stall only that process. Web pages go through it too, as parsing deeply nested HTML can take minutes |
| Office files are edited in Rust, changing only the text concerned | Everything else in the file stays as it was. No office suite is needed |
| Text in PDFs is read, not edited | PDFs hold placed glyphs, not text. Edits would look right only by luck |
| Deleting a profile keeps its files, which become global | Files are not lost by accident |
| Skills the assistant writes need approval | They are instructions for all later chats, so a web page must not be able to plant one |
| Reading pages says honestly what it is in the user agent | Some sites and DuckDuckGo may refuse it. Pretending to be a person's browser is not right |
| Searches can go to the owner's own SearXNG server, `web.searxng_url` | Added 2026-12-24, as DuckDuckGo answered even single searches with a captcha. It needs no account or key. Only an admin can set it, and only it may be on a private address |
| MCP through `rmcp`, the official Rust SDK | Maintained, with OAuth |
| Local MCP servers run as commands do: on this Mac for admins, in the sandbox for others | The same rules for all code. They cannot use Secret's own tools |
| Remote MCP servers must use https and a public address, except for admins | As with model servers |
| A sign-in to an MCP server is finished by the person's own signed-in app | Otherwise someone could be tricked into connecting an attacker's account |
| MCP tools ask by default | Nobody knows what they do |
| The assistant can set up MCP servers, but a person confirms it every time | A new server can run programs and send data out. Keys given in a chat stay in that chat, unencrypted, but are left out of the audit log. The app takes them without a chat |
| With many MCP tools, a chat searches for them | Long lists cost context and confuse small models |
| The browser is Debian's Chromium in the user's sandbox, for everyone | Web pages are the most hostile thing the assistant meets. On this Mac, one hole would reach everything. Cookies are kept apart by the virtual machines, and the sandbox's proxy already allows only public addresses |
| It is spoken with over a pipe with about 600 lines of our own, not `chromiumoxide` | Nothing listens on a port, and the channel into the sandbox already exists. Only about fifteen commands of the protocol are needed. The crates were looked at, not tried out |
| Pages are shown as text with numbered elements | Works with models that cannot see, and costs less |
| Clicking and typing asks, in the page's own words | The assistant could be misled about what a button does. If the element says something else by then, it is not used |
| Secret builds its own sandbox image | It adds Chromium and Node to the Python image. Most local MCP servers need Node |
| Email arrives at an address with a random secret, of which only a hash is kept | The owner's Cloudflare Email Worker sends nothing else to go by. The secret is left out of logs |
| The whole message is stored in Postgres before answering 201 | The Worker forwards or gives up based on that answer. It is part of the backup, and a repeated delivery is recognised by its hash |
| Mail that cannot be parsed is kept too | It would not be sent again |

A bug from milestone 3 was fixed on the way: the smoothed load could let a chat start too early right after another.

## Tested
- Documents that Secret edited, opened with python-docx, openpyxl, python-pptx, pypdf, and Apple's textutil.
- The owner's Worker code, unchanged, in Node against a running server: stored, 20 MB, refused sender, replaced address. Not yet from Cloudflare itself.
- The browser on a site of its own in the sandbox, and by hand on Wikipedia, GitHub, YouTube, and one with an expired certificate.
- MCP: our own servers for all features and OAuth, and `@modelcontextprotocol/server-everything` through `npx` in a sandbox. No real server with OAuth.

## Known limits
- `read_page` and `open_page` can send data out in an address. The assistant is told not to, but a page could mislead it. Set rules for them to `ask` where that matters.
- The browser does not download files, shows nothing of frames from other sites, and cannot solve captchas. Passwords have to be typed by the assistant, so it sees them. Its pictures are saved for the user; the assistant does not look at them.
- Excel recalculates formulas when a file is opened. Until then, other programs may show old results.
- Images are sent to models as they are, up to 20 MB and the newest 8 of a chat.
- Mail shows the sender as the message gives it, as the Worker does not pass on the real one.
- An update of Secret can need a new sandbox image, and old ones stay until `container image rm`.
- `ttf-parser`, which reads fonts for PDFs, is unmaintained. It has no known hole and runs only in the limited process.

Not built: offering Secret as an MCP server, sub-agents, and transcribing audio attachments, which comes with milestone 8.

//! The browser, with a site that runs next to it in the sandbox. Needs the
//! built-in image: `secret sandbox setup`.

use super::execution::{call, has_sandbox, yes};
use super::*;
use secret_exec::{BUILT_IN, Sandboxes};

const SITE: &str = r#"
import http.server, urllib.parse
PAGE = """<title>Shop</title><h1>Cats</h1><script>
localStorage.visits = +(localStorage.visits || 0) + 1; alert('hello');
document.addEventListener('DOMContentLoaded', () => { visits.textContent = 'Visit ' + localStorage.visits;
  setTimeout(() => { late.textContent = 'Late news'; swap.onclick = () => { swap.textContent = 'Buy two'; }; }, 200); });
</script><p id=visits></p><p id=late></p><p style="display:none">invisible</p>
<form action=/found><label>Search <input name=q value=old></label>
<select name=size aria-label=Size><option>Small<option>Large</select><button>Go</button></form>
<a href=/found?q=popup target=_blank>In a new tab</a> <button id=swap type=button>Buy one</button>
<my-box></my-box><script>customElements.define('my-box', class extends HTMLElement { connectedCallback() {
this.attachShadow({mode: 'open'}).innerHTML = '<button onclick="late.textContent=`From the shadow`">Shadow</button>'; } });</script>"""
class Site(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        query = urllib.parse.urlparse(self.path).query
        body = "<title>Found</title><p>Results for " + query + "</p>" if query else PAGE
        self.send_response(200); self.send_header("Content-Type", "text/html"); self.end_headers()
        self.wfile.write(body.encode())
http.server.ThreadingHTTPServer(("127.0.0.1", 8000), Site).serve_forever()
"#;

/// The number of an element in what a page shows.
fn number(page: &str, element: &str) -> u64 {
    let (before, _) = page
        .split_once(element)
        .unwrap_or_else(|| panic!("no {element}: {page}"));
    let (_, number) = before.rsplit_once('[').unwrap();
    number.trim().parse().unwrap()
}

impl World {
    /// Says something in a chat and returns the answer.
    async fn next(&self, chat: &Started, text: &str) -> String {
        let run = self.reply(&self.bob, chat, text).await;
        self.reaches(&self.bob, &run, "complete").await;
        let detail = self.detail(&self.bob, chat).await;
        detail.visible().last().unwrap().body.clone()
    }
}

#[tokio::test]
async fn the_browser_reads_and_uses_pages() {
    if !has_sandbox().await || Sandboxes::check(BUILT_IN).await.is_err() {
        eprintln!("skipped: no built-in sandbox image");
        return;
    }
    let w = World::new(&["caller"], Some(4)).await;
    let bob = &w.bob;
    w.set("sandbox.disk_gb", json!(1)).await;
    let serve = json!({ "code": SITE, "background": true });
    let chat = w.ask(bob, &call("run_python", serve)).await;
    w.reaches(bob, &chat, "complete").await;

    let open = call("open_page", json!({ "url": "http://localhost:8000/" }));
    let mut page = String::new();
    for _ in 0..20 {
        page = w.next(&chat, &open).await;
        if page.contains("# Cats") {
            break;
        }
        // Python takes a while to start on a busy machine.
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    for part in [
        "Shop",
        "Visit 1",
        "Late news",
        "text: Search (\"old\")",
        "Small | Large",
    ] {
        assert!(page.contains(part), "{part}: {page}");
    }
    assert!(!page.contains("invisible"), "{page}");

    // Using it asks first, with what the page says is there.
    let go = |args: Value| call("use_page", args);
    let field = number(&page, "text: Search");
    let typed = go(json!({ "action": "type", "element": field, "text": "tabby & co" }));
    let run = w.reply(bob, &chat, &typed).await;
    w.reaches(bob, &run, "waiting").await;
    let asked = w.engine.approvals(bob).await.unwrap().remove(0);
    assert!(
        asked
            .reason
            .contains("type into the text \"Search\" on localhost"),
        "{}",
        asked.reason
    );
    w.engine.decide(bob, asked.id, yes()).await.unwrap();
    w.reaches(bob, &run, "complete").await;
    w.allow(bob, "use_page").await;

    let page = w.next(&chat, &call("view_page", json!({}))).await;
    assert!(page.contains("tabby & co"), "{page}");
    let size = number(&page, "select: Size");
    let chosen = json!({ "action": "choose", "element": size, "text": "Large" });
    let page = w.next(&chat, &go(chosen)).await;
    let button = json!({ "action": "click", "element": number(&page, "button: Go") });
    let page = w.next(&chat, &go(button)).await;
    assert!(page.contains("q=tabby+%26+co&size=Large"), "{page}");
    let page = w.next(&chat, &go(json!({ "action": "back" }))).await;
    let shadow = json!({ "action": "click", "element": number(&page, "button: Shadow") });
    let page = w.next(&chat, &go(shadow)).await;
    assert!(page.contains("From the shadow"), "{page}");

    // A page that changes under the assistant is not used by mistake.
    let buy = json!({ "action": "click", "element": number(&page, "button: Buy one") });
    let both = format!("{}\n{}", go(buy.clone()), go(buy));
    let page = w.next(&chat, &both).await;
    assert!(page.contains("Buy two"), "{page}");

    // New tabs are followed, and left by going back.
    let link = json!({ "action": "click", "element": number(&page, "link: In a new tab") });
    let page = w.next(&chat, &go(link)).await;
    assert!(page.contains("q=popup"), "{page}");
    let page = w.next(&chat, &go(json!({ "action": "back" }))).await;
    assert!(page.contains("# Cats"), "{page}");
    let picture = w.next(&chat, &call("capture_page", json!({}))).await;
    assert!(picture.contains("page.jpg"), "{picture}");

    // This machine and its network are out of reach, and files are too.
    for url in [
        "http://192.168.1.1/",
        "http://169.254.169.254/",
        "file:///etc/passwd",
    ] {
        let page = w
            .next(&chat, &call("open_page", json!({ "url": url })))
            .await;
        let refused = page.contains("Not done") || page.contains("not on the public internet");
        assert!(refused, "{url}: {page}");
    }

    // The profile outlives the browser, until it is erased.
    w.engine.tools().browsers().close().await;
    let page = w.next(&chat, &open).await;
    let visits = |page: &str| {
        page.split("Visit ").nth(1).unwrap()[..1]
            .parse::<u32>()
            .unwrap()
    };
    assert!(visits(&page) > 1, "{page}");
    w.engine.erase_browser(bob).await.unwrap();
    let page = w.next(&chat, &open).await;
    assert_eq!(visits(&page), 1, "{page}");
    w.engine.shut_down().await;
    w.engine
        .commands()
        .reset_sandbox(bob.user_id.unwrap(), true)
        .await
        .unwrap();
}

/// Uses the real internet, and a published MCP server:
/// `cargo test -p secret-core --test engine real -- --ignored --nocapture`.
#[tokio::test]
#[ignore]
async fn real_sites_and_a_real_mcp_server_work_in_the_sandbox() {
    let w = World::new(&["caller"], Some(4)).await;
    let bob = &w.bob;
    let chat = w.ask(bob, "hi").await;
    w.reaches(bob, &chat, "complete").await;
    for (url, expected) in [
        ("https://example.com", "Example Domain"),
        ("https://en.wikipedia.org/wiki/Cat", "domestic"),
        ("https://github.com/rust-lang/rust", "rust-lang"),
        ("https://www.youtube.com/", "YouTube"),
        ("https://expired.badssl.com", "Not done: net::ERR_"),
    ] {
        let started = std::time::Instant::now();
        let page = w
            .next(&chat, &call("open_page", json!({ "url": url })))
            .await;
        let found = page.contains(expected);
        let start: String = page.chars().take(700).collect();
        println!("=== {url} found {found}, {:?}\n{start}", started.elapsed());
        assert!(found, "{url}");
    }
    let server = secret_tools::NewMcpServer {
        name: "everything".into(),
        command: Some("npx -y @modelcontextprotocol/server-everything".into()),
        url: None,
        secrets: None,
        enabled: true,
        profile_id: None,
        allow: true,
    };
    w.engine.save_mcp_server(bob, server).await.unwrap();
    let known = w.engine.check_mcp_server(bob, "everything").await.unwrap();
    println!("=== MCP {:?}", known.error);
    let echo = call("everything__echo", json!({ "message": "from npx" }));
    let said = w.next(&chat, &echo).await;
    assert!(said.contains("Echo: from npx"), "{said}");
    w.engine.shut_down().await;
    let user_id = bob.user_id.unwrap();
    let commands = w.engine.commands();
    commands.reset_sandbox(user_id, true).await.unwrap();
}

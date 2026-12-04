//! HTTP for `web_fetch` and `web_search`: public internet only. The model
//! picks the URLs, so a page it was shown could point it at the router, a
//! cloud metadata endpoint or a dev server on localhost; those are refused,
//! on the first hop and on every redirect.

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, Url};

const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 5;
/// Bytes read from a response; the rest is dropped unread.
pub(crate) const MAX_BODY: usize = 5 * 1024 * 1024;
/// Some sites refuse clients that do not look like a browser at all.
const USER_AGENT: &str = concat!("Mozilla/5.0 (compatible; sqwrt/", env!("CARGO_PKG_VERSION"), ")");

/// A client that only reaches public addresses, plus `allow` for tests
/// against a local server.
#[derive(Clone)]
pub(crate) struct Net {
    pub client: Client,
    allow: Arc<[SocketAddr]>,
}

impl Net {
    /// The shared client the tools use.
    pub fn public() -> &'static Net {
        static NET: OnceLock<Net> = OnceLock::new();
        NET.get_or_init(|| Net::allowing(Vec::new()))
    }

    pub fn allowing(allow: Vec<SocketAddr>) -> Net {
        let allow: Arc<[SocketAddr]> = allow.into();
        let hops = allow.clone();
        let redirects = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error(format!("more than {MAX_REDIRECTS} redirects"))
            } else if let Err(e) = check(attempt.url(), &hops) {
                attempt.error(e)
            } else {
                attempt.follow()
            }
        });
        let client = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(TIMEOUT)
            .connect_timeout(Duration::from_secs(10))
            .redirect(redirects)
            .dns_resolver(Arc::new(PublicOnly))
            // A proxy would resolve names itself, past the check.
            .no_proxy()
            .build()
            .expect("http client");
        Net { client, allow }
    }

    /// A client for a server the user configured, such as a search
    /// instance of their own on localhost or their network: the model
    /// picks none of its URLs, so local addresses are fine there.
    pub fn configured() -> &'static Client {
        static CLIENT: OnceLock<Client> = OnceLock::new();
        CLIENT.get_or_init(|| {
            Client::builder()
                .user_agent(USER_AGENT)
                .timeout(TIMEOUT)
                .connect_timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
                .build()
                .expect("http client")
        })
    }

    /// Refuse what is not http(s) or names a private address outright.
    pub fn check(&self, url: &Url) -> Result<(), String> {
        check(url, &self.allow)
    }
}

/// A response read up to [`MAX_BODY`].
pub(crate) struct Body {
    pub url: Url,
    pub status: reqwest::StatusCode,
    pub content_type: String,
    pub bytes: Vec<u8>,
    /// The body went on past the cap.
    pub cut: bool,
}

/// GET `req` and read its body, capped.
pub(crate) async fn get(req: reqwest::RequestBuilder) -> Result<Body, String> {
    let mut resp = req.send().await.map_err(describe)?;
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let (url, status) = (resp.url().clone(), resp.status());
    let mut bytes = Vec::new();
    let mut cut = false;
    while let Some(chunk) = resp.chunk().await.map_err(describe)? {
        let room = MAX_BODY - bytes.len();
        if chunk.len() > room {
            bytes.extend_from_slice(&chunk[..room]);
            cut = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Body { url, status, content_type, bytes, cut })
}

fn check(url: &Url, allow: &[SocketAddr]) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("only http and https URLs can be fetched, not {}:", url.scheme()));
    }
    let Some(host) = url.host_str() else { return Err("the URL has no host".into()) };
    // Names are checked once resolved, see `PublicOnly`; the URL parser
    // already turned forms like `2130706433` into dotted addresses.
    let Ok(ip) = host.trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>() else { return Ok(()) };
    let port = url.port_or_known_default().unwrap_or(0);
    if public(ip) || allow.contains(&SocketAddr::new(ip, port)) {
        Ok(())
    } else {
        Err(format!("{ip} is a private or local address; only the public internet can be fetched"))
    }
}

/// Resolves names and keeps only public addresses, so a name that points
/// at 127.0.0.1 is refused like the address itself.
struct PublicOnly;

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let ok: Vec<SocketAddr> = found.iter().copied().filter(|a| public(a.ip())).collect();
            if ok.is_empty() && !found.is_empty() {
                return Err(format!("{host} resolves to a private or local address; only the public internet can be fetched").into());
            }
            Ok(Box::new(ok.into_iter()) as Addrs)
        })
    }
}

/// Whether `ip` is on the public internet: not loopback, private, link-local
/// (cloud metadata lives there), carrier NAT, multicast or reserved.
pub(crate) fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a == 198 && (b == 18 || b == 19))
                || (a == 192 && b == 0 && v4.octets()[2] == 0))
        }
        IpAddr::V6(v6) => {
            // ::ffff:10.0.0.1 and the NAT64 prefix carry an IPv4 address.
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public(IpAddr::V4(v4));
            }
            let seg = v6.segments();
            if seg[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
                let [a, b] = seg[6].to_be_bytes();
                let [c, d] = seg[7].to_be_bytes();
                return public(IpAddr::V4([a, b, c, d].into()));
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                // Deprecated site-local, and the old IPv4-compatible form.
                || (seg[0] & 0xffc0) == 0xfec0
                || seg[..6] == [0; 6])
        }
    }
}

/// An error with its causes: reqwest's own message rarely says what failed.
pub(crate) fn describe(e: reqwest::Error) -> String {
    if e.is_timeout() {
        return format!("timed out after {}s", TIMEOUT.as_secs());
    }
    let mut msg = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(s) = source {
        let s_msg = s.to_string();
        if !msg.contains(&s_msg) {
            msg.push_str(": ");
            msg.push_str(&s_msg);
        }
        source = s.source();
    }
    msg
}

/// Readable Markdown from a page at `base`: its title and the main content,
/// without scripts, styles, navigation and images.
pub(crate) fn html_to_markdown(html: &str, base: &Url) -> (Option<String>, String) {
    let doc = scraper::Html::parse_document(html);
    let select = |css: &str| scraper::Selector::parse(css).expect("selector");
    let title = doc
        .select(&select("title"))
        .next()
        .map(|t| squash(&t.text().collect::<String>()))
        .filter(|t| !t.is_empty());
    // Pages that mark their content say where it is; the rest is menus.
    let main = ["main", "article", "[role=main]", "body"].iter().find_map(|css| doc.select(&select(css)).next());
    let part = main.map_or_else(|| html.to_owned(), |m| m.html());
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec!["script", "style", "noscript", "template", "svg", "iframe", "nav", "img", "button", "select"])
        .build();
    let md = converter.convert(&part).unwrap_or_default();
    (title, tidy(&absolute_links(&md, base)))
}

/// Links the model can fetch as they are: relative ones joined to the
/// page's URL, tooltips dropped. Links within the page stay short.
fn absolute_links(md: &str, base: &Url) -> String {
    static LINK: OnceLock<regex::Regex> = OnceLock::new();
    let link = LINK.get_or_init(|| regex::Regex::new(r#"\]\(([^)\s]+)(?: "[^"]*")?\)"#).expect("regex"));
    link.replace_all(md, |c: &regex::Captures| {
        let target = &c[1];
        let full = match target.starts_with('#') {
            true => target.to_owned(),
            false => base.join(target).map_or_else(|_| target.to_owned(), String::from),
        };
        format!("]({full})")
    })
    .into_owned()
}

/// Runs of whitespace as one space.
pub(crate) fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Trailing spaces off, at most one blank line in a row.
fn tidy(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut blank = 0;
    for line in md.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses_are_not_public() {
        for ip in [
            "127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0",
            "255.255.255.255", "224.0.0.1", "::1", "::", "fd00::1", "fe80::1", "::ffff:127.0.0.1",
            "::ffff:192.168.0.1", "64:ff9b::a00:1",
        ] {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "93.184.216.34", "2606:4700::1111", "64:ff9b::101:101"] {
            assert!(public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn urls_are_checked_before_connecting() {
        let ok = |u: &str| check(&Url::parse(u).unwrap(), &[]);
        assert!(ok("https://example.com/a").is_ok());
        assert!(ok("http://127.0.0.1:8080/").unwrap_err().contains("private or local"));
        assert!(ok("http://[::1]/").is_err());
        assert!(ok("http://2130706433/").is_err(), "127.0.0.1 as a number");
        assert!(ok("file:///etc/passwd").unwrap_err().contains("only http and https"));
        let local: SocketAddr = "127.0.0.1:4000".parse().unwrap();
        assert!(check(&Url::parse("http://127.0.0.1:4000/").unwrap(), &[local]).is_ok());
        assert!(check(&Url::parse("http://127.0.0.1:4001/").unwrap(), &[local]).is_err());
    }

    #[test]
    fn html_becomes_markdown_without_the_chrome() {
        let html = r##"<!doctype html><html><head><title> Release  notes </title>
            <style>body { color: red }</style><script>alert("hi")</script></head>
            <body><nav><a href="/">Home</a> <a href="/docs">Docs</a></nav>
            <main><h1>Version 2</h1><p>Adds <b>fast</b> mode. See <a href="../fast" title="Fast mode">the guide</a>
            and <a href="#flags">the flags</a>.</p>
            <img src="data:image/png;base64,AAAA" alt="chart">
            <ul><li>one</li><li>two</li></ul><pre><code>cargo run</code></pre></main>
            <footer>© 2025</footer></body></html>"##;
        let (title, md) = html_to_markdown(html, &Url::parse("https://x.dev/docs/v2/").unwrap());
        assert_eq!(title.as_deref(), Some("Release notes"));
        assert!(md.starts_with("# Version 2"), "{md}");
        assert!(md.contains("Adds **fast** mode. See [the guide](https://x.dev/docs/fast) and [the flags](#flags)."), "{md}");
        assert!(md.contains("one") && md.contains("two") && md.contains("cargo run"), "{md}");
        for gone in ["alert", "color: red", "Home", "data:image", "© 2025"] {
            assert!(!md.contains(gone), "{gone} in {md}");
        }
    }

    #[test]
    fn a_page_without_main_keeps_its_body() {
        let (title, md) = html_to_markdown("<p>just text</p>\n\n\n<p>more</p>", &Url::parse("https://x.dev").unwrap());
        assert_eq!(title, None);
        assert_eq!(md, "just text\n\nmore");
    }
}

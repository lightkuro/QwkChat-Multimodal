"""Reads one web page for QwkChat and gives back its text. The app runs it inside the SearXNG container, so a page's
own code and markup are never handled on the PC itself. Standard library only.

stdin:  {"url": "https://…", "proxy": ""}
stdout: {"url", "title", "text", "links": [[text, url], …], "cut": bool}  or  {"error": "…"}

It goes out the way the searches do: through the proxy (socks5h://… or http://…) when there is one, otherwise from
the container's network (the VPN's own on that route). It never opens an address on the home network or this PC,
sends no cookies and no referrer, runs no scripts, and keeps nothing."""
import base64, http.client, ipaddress, json, os, re, socket, ssl, sys, time, zlib
from html.parser import HTMLParser
from urllib.parse import quote, unquote, urljoin, urlsplit, urlunsplit

PROXY = ""
MAX_BYTES = 4 << 20
MAX_TEXT = 200_000
MAX_LINKS = 60
TIMEOUT = 25
PORTS = (80, 443, 8080, 8443)


class Refused(Exception):
    pass


def public(ip):
    ip = ipaddress.ip_address(ip)
    v4 = getattr(ip, "ipv4_mapped", None) or getattr(ip, "sixtofour", None)
    return ip.is_global and not ip.is_multicast and (v4 is None or public(str(v4)))


def check(url):
    """The parts of a URL that may be opened: (scheme, host, port, path)."""
    u = urlsplit(url)
    if u.scheme not in ("http", "https") or not u.hostname:
        raise Refused("only http and https pages can be read")
    if u.username or u.password:
        raise Refused("the address holds a login")
    try:
        port = u.port or (443 if u.scheme == "https" else 80)
    except ValueError:
        raise Refused("the address has a bad port")
    if port not in PORTS:
        raise Refused("that port isn't a web page's")
    host = u.hostname.rstrip(".").lower()
    try:
        ipaddress.ip_address(host)
        literal = True
    except ValueError:
        literal = False
    if literal:
        if not public(host):
            raise Refused("that address is on a private network")
    else:
        try:
            host = host.encode("idna").decode()
        except UnicodeError:
            raise Refused("the address isn't valid")
        # (numbers that some resolvers would read as an IP address, and names only a home network knows)
        if "." not in host or re.fullmatch(r"[0-9a-fx.]*\.?(0x[0-9a-f]+|[0-9]+)", host) or host.endswith((".local", ".localhost", ".internal", ".lan", ".home", ".home.arpa", ".ts.net")):
            raise Refused("that address is on a private network")
    path = quote(u.path or "/", safe="/%:@!$&'()*+,;=~-._") + ("?" + quote(u.query, safe="/%:@!$&'()*+,;=~-._?") if u.query else "")
    return u.scheme, host, port, path


def recv_exact(s, n):
    b = b""
    while len(b) < n:
        x = s.recv(n - len(b))
        if not x:
            raise OSError("the proxy closed the connection")
        b += x
    return b


def socks5(s, host, port, user, password):
    s.sendall(b"\x05\x02\x00\x02" if user else b"\x05\x01\x00")
    how = recv_exact(s, 2)[1]
    if how == 2 and user:
        u, p = user.encode(), password.encode()
        s.sendall(b"\x01" + bytes([len(u)]) + u + bytes([len(p)]) + p)
        if recv_exact(s, 2)[1] != 0:
            raise OSError("the proxy refused the login")
    elif how != 0:
        raise OSError("the proxy wants a login")
    # the name goes to the proxy as it is: nothing is looked up here
    h = host.encode()
    s.sendall(b"\x05\x01\x00\x03" + bytes([len(h)]) + h + port.to_bytes(2, "big"))
    code, _, kind = recv_exact(s, 4)[1:]
    if code != 0:
        raise OSError("the proxy couldn't reach the site")
    recv_exact(s, (4 if kind == 1 else 16 if kind == 4 else recv_exact(s, 1)[0]) + 2)


def trust():
    c = ssl.create_default_context()
    if not c.cert_store_stats()["x509_ca"]:
        for f in ("/etc/ssl/certs/ca-certificates.crt", "/etc/ssl/cert.pem"):
            if os.path.exists(f):
                c.load_verify_locations(f)
                break
    return c


def connect(host, port, left):
    if PROXY:
        p = urlsplit(PROXY)
        s = socket.create_connection((p.hostname, p.port or 1080), timeout=left)
        s.settimeout(left)
        user, password = unquote(p.username or ""), unquote(p.password or "")
        if p.scheme.startswith("socks5"):
            socks5(s, host, port, user, password)
            return s
        if p.scheme == "https":
            s = trust().wrap_socket(s, server_hostname=p.hostname)
        auth = "Proxy-Authorization: Basic %s\r\n" % base64.b64encode(f"{user}:{password}".encode()).decode() if user else ""
        s.sendall(f"CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n{auth}\r\n".encode())
        head = b""
        while b"\r\n\r\n" not in head and len(head) < 16384:
            x = s.recv(1)
            if not x:
                break
            head += x
        if head.split(b" ")[1:2] != [b"200"]:
            raise OSError("the proxy couldn't reach the site")
        return s
    # checked and used as one: the name can't turn into a private address in between
    found = [a[4][0] for a in socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)]
    if not found or not all(public(ip) for ip in found):
        raise Refused("that address is on a private network")
    err = None
    for ip in sorted(found, key=lambda i: ":" in i)[:4]:
        try:
            s = socket.create_connection((ip, port), timeout=min(left, 8))
            s.settimeout(left)
            return s
        except OSError as e:
            err = e
    raise err


def unpack(body, how):
    if how in ("gzip", "x-gzip"):
        d = zlib.decompressobj(31)
    elif how == "deflate":
        d = zlib.decompressobj(15 if body[:1] == b"\x78" else -15)
    else:
        return body
    return d.decompress(body, MAX_BYTES)


def fetch(url):
    until = time.monotonic() + TIMEOUT
    for _ in range(6):
        scheme, host, port, path = check(url)
        left = until - time.monotonic()
        if left <= 0:
            raise OSError("the site took too long")
        s = connect(host, port, left)
        try:
            if scheme == "https":
                s = trust().wrap_socket(s, server_hostname=host)
            c = http.client.HTTPConnection(host, port)
            c.sock = s
            c.request("GET", path, headers={"User-Agent": "Mozilla/5.0 (compatible; PageReader/1.0)", "Accept": "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.5", "Accept-Language": "en,*;q=0.5", "Accept-Encoding": "gzip, deflate", "Connection": "close"})
            r = c.getresponse()
            if r.status in (301, 302, 303, 307, 308) and r.getheader("Location"):
                url = urljoin(url, r.getheader("Location"))
                continue
            kind = (r.getheader("Content-Type") or "").lower()
            body = b""
            while len(body) < MAX_BYTES:
                if time.monotonic() > until:
                    break
                x = r.read(65536)
                if not x:
                    break
                body += x
            if r.status >= 400:
                raise OSError(f"the site answered {r.status} {http.client.responses.get(r.status, '')}".strip())
            return url, kind, unpack(body, (r.getheader("Content-Encoding") or "").strip().lower())
        finally:
            s.close()
    raise OSError("the site kept redirecting")


SKIP = {"script", "style", "noscript", "template", "svg", "canvas", "iframe", "object", "select", "button", "dialog"}
EDGES = {"nav", "footer", "aside", "form", "header"}
BLOCK = {"p", "div", "section", "article", "main", "ul", "ol", "table", "tr", "blockquote", "pre", "figure", "figcaption", "dl", "dt", "dd", "br", "hr", "h1", "h2", "h3", "h4", "h5", "h6", "li", "header", "footer", "nav", "aside", "form", "details", "summary"}
VOID = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"}


class Page(HTMLParser):
    def __init__(self, base):
        super().__init__(convert_charrefs=True)
        self.base, self.title, self.in_title = base, "", False
        # (text, inside main or article, inside a menu, header or footer)
        self.out, self.links = [], []
        self.stack, self.href, self.words = [], None, []

    def inside(self, names):
        return any(t in names for t in self.stack)

    def put(self, text):
        # (an article's own header holds its heading, so there it counts)
        core = self.inside({"main", "article"})
        edge = self.inside(EDGES - {"header"} if core else EDGES)
        self.out.append((text, core and not edge, edge))

    def handle_starttag(self, tag, attrs):
        if tag == "title" and not self.title and "svg" not in self.stack:
            self.in_title = True
        if tag not in VOID:
            self.stack.append(tag)
        if len(self.stack) > 400:
            del self.stack[0]
        if self.inside(SKIP):
            return
        if tag in BLOCK:
            self.put("\n")
        if tag == "li":
            self.put("- ")
        elif tag in ("h1", "h2", "h3", "h4", "h5", "h6"):
            self.put("\n" + "#" * int(tag[1]) + " ")
        elif tag in ("td", "th"):
            self.put(" | ")
        elif tag == "a":
            self.href, self.words = dict(attrs).get("href"), []
            self.put("\x01")

    def handle_endtag(self, tag):
        if tag == "title":
            self.in_title = False
        skipped = self.inside(SKIP)
        if tag == "a" and self.href and not skipped:
            url, words = urljoin(self.base, self.href.strip()), " ".join("".join(self.words).split())
            if url.startswith(("http://", "https://")) and len(words) > 2 and not self.inside(EDGES):
                self.links.append([words[:120], url.split("#")[0]])
            self.href = None
        if tag == "a" and not skipped:
            self.put("\x02")
        if tag in self.stack:
            while self.stack.pop() != tag:
                pass
        if tag in BLOCK and not skipped:
            self.put("\n")

    def handle_data(self, data):
        if self.in_title:
            self.title += data
        elif not self.inside(SKIP):
            self.put(data if "pre" in self.stack else re.sub(r"\s+", " ", data))
            if self.href:
                self.words.append(data)


def tidy(text):
    """Lines without the blanks between list items, and without menus: long runs of short items that are only links
    (\\x01…\\x02 marks a link's words)."""
    lines = []
    for l in text.split("\n"):
        l = re.sub(r"[ \t\u00a0]+", " ", l).strip()
        if re.fullmatch(r"[-|#\x01\x02 ]+", l):
            continue
        if l or (lines and lines[-1]):
            lines.append(l)
    lines = [l for i, l in enumerate(lines) if l or not (i + 1 < len(lines) and lines[i - 1].startswith("- ") and lines[i + 1].startswith("- "))]
    out, i = [], 0
    while i < len(lines):
        k = i
        while k < len(lines) and re.fullmatch(r"- ?\x01[^\x01\x02]{0,40}\x02 ?", lines[k]):
            k += 1
        if k - i < 8:
            k = max(k, i + 1)
            out += lines[i:k]
        i = k
    return re.sub(r"[\x01\x02]", "", "\n".join(out)).strip()


def charset(kind, body):
    m = re.search(r"charset=[\"']?([\w-]+)", kind) or re.search(r"<meta[^>]+charset=[\"']?([\w-]+)", body[:4096].decode("latin-1"), re.I)
    return m.group(1) if m else "utf-8"


def decode(kind, body):
    try:
        return body.decode(charset(kind, body), "replace")
    except LookupError:
        return body.decode("utf-8", "replace")


def read(url):
    url, kind, body = fetch(url)
    head = body[:512].lstrip().lower()
    if "html" in kind or head.startswith((b"<!doctype html", b"<html")):
        p = Page(url)
        p.feed(decode(kind, body))
        p.close()
        # the article alone when the page marks it, else everything but menus and footers, else all of it
        for pick in (lambda t: t[1], lambda t: not t[2], lambda t: True):
            text = tidy("".join(t[0] for t in p.out if pick(t)))
            if len(text) > 400:
                break
        title, links = " ".join(p.title.split())[:200], []
        for l in p.links:
            if l[1] != url and all(l[1] != k[1] for k in links):
                links.append(l)
    elif kind.startswith("text/") or any(k in kind for k in ("json", "xml", "javascript")) or not kind:
        text, title, links = decode(kind, body).strip(), "", []
    else:
        raise Refused(f"it isn't a text page ({kind.split(';')[0]})")
    if not text:
        raise Refused("the page has no text without running its scripts")
    return {"url": url, "title": title, "text": text[:MAX_TEXT], "links": links[:MAX_LINKS], "cut": len(text) > MAX_TEXT or len(body) >= MAX_BYTES}


def answer(ask):
    try:
        return read(str(ask["url"]).strip())
    except Refused as e:
        return {"error": str(e)}
    except ssl.SSLError:
        return {"error": "the site's security certificate isn't valid"}
    except (TimeoutError, socket.timeout):
        return {"error": "the site took too long"}
    except socket.gaierror:
        return {"error": "there's no site at that address"}
    except OSError as e:
        return {"error": str(e.strerror or e)[:200]}
    except Exception as e:
        return {"error": f"the page couldn't be read ({type(e).__name__})"}


if __name__ == "__main__":
    ask = json.loads(sys.stdin.buffer.read(65536))
    PROXY = ask.get("proxy", "")
    sys.stdout.buffer.write(json.dumps(answer(ask)).encode())

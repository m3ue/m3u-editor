//! ffprobe, held to public addresses when the owner of the stream it opens must be.
//!
//! ffprobe follows redirects and playlists on its own, so checking its URL isn't enough. A
//! restricted one runs behind an HTTP proxy on loopback that lives as long as it does: each
//! host it asks for is resolved once, refused when it's private, and connected to at the very
//! address that was checked. The m3u-proxy does the same for FFmpeg (`guarded_tools.py`).

use std::io;
use std::process::Output;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use laravel::http::client::reqwest::Url;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::network_guard::ip_is_private;

/// What a restricted ffprobe may open: HTTP, which the proxy sees, and what it's built on.
const PROTOCOLS: &str = "http,https,httpproxy,tcp,tls,crypto,data";
const HEAD_LIMIT: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Run ffprobe with these arguments. Dropping the future stops it.
pub async fn run(arguments: &[&str], reach_private: bool) -> io::Result<Output> {
    let mut command = tokio::process::Command::new("ffprobe");
    command.kill_on_drop(true);
    if reach_private {
        return command.args(arguments).output().await;
    }

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let proxy = format!("http://{}", listener.local_addr()?);
    let output = command
        .args(["-protocol_whitelist", PROTOCOLS])
        .args(arguments)
        .env_remove("no_proxy")
        .env("http_proxy", proxy)
        .output();
    tokio::pin!(output);
    let upstream = Upstream::from_env();
    let mut connections = FuturesUnordered::new();
    loop {
        tokio::select! {
            output = &mut output => return output,
            accepted = listener.accept() => {
                if let Ok((client, _)) = accepted {
                    connections.push(serve(client, &upstream));
                }
            }
            Some(()) = connections.next(), if !connections.is_empty() => {}
        }
    }
}

/// The server's own HTTP proxy, which ffprobe would have used: `http_proxy`, less `no_proxy`.
#[derive(Default)]
struct Upstream {
    proxy: Option<Url>,
    direct: Vec<String>,
}

impl Upstream {
    fn from_env() -> Self {
        Self::new(
            std::env::var("http_proxy").ok().as_deref(),
            std::env::var("no_proxy").ok().as_deref(),
        )
    }

    fn new(proxy: Option<&str>, no_proxy: Option<&str>) -> Self {
        Self {
            proxy: proxy
                .and_then(|proxy| Url::parse(proxy).ok())
                .filter(|proxy| proxy.scheme() == "http" && proxy.host_str().is_some()),
            direct: no_proxy
                .unwrap_or_default()
                .split([',', ' '])
                .map(|host| host.trim_start_matches(['*', '.']).to_lowercase())
                .collect::<Vec<_>>(),
        }
    }

    fn for_host(&self, host: &str) -> Option<&Url> {
        let host = host.to_lowercase();
        let direct = self.direct.iter().any(|entry| {
            !entry.is_empty()
                && host
                    .strip_suffix(entry.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        });
        self.proxy.as_ref().filter(|_| !direct)
    }
}

/// Why a request wasn't made.
enum Failure {
    Refused(String),
    Failed,
}

impl From<io::Error> for Failure {
    fn from(_: io::Error) -> Self {
        Self::Failed
    }
}

/// One of ffprobe's connections: its request made for it, then both directions relayed.
async fn serve(mut client: TcpStream, upstream: &Upstream) {
    match open(&mut client, upstream).await {
        Ok(mut remote) => {
            // Either side leaving ends the exchange, as it was the connection's one request
            let (mut from_client, mut to_client) = client.split();
            let (mut from_remote, mut to_remote) = remote.split();
            tokio::select! {
                _ = tokio::io::copy(&mut from_client, &mut to_remote) => {}
                _ = tokio::io::copy(&mut from_remote, &mut to_client) => {}
            }
        }
        Err(failure) => {
            let status = match failure {
                Failure::Refused(message) => {
                    tracing::warn!("Refused a stream check's request: {message}");
                    "403 Forbidden"
                }
                Failure::Failed => "502 Bad Gateway",
            };
            let answer = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let _ = client.write_all(answer.as_bytes()).await;
        }
    }
}

async fn open(client: &mut TcpStream, upstream: &Upstream) -> Result<TcpStream, Failure> {
    let mut received = Vec::new();
    let end = loop {
        if let Some(at) = received.windows(4).position(|window| window == b"\r\n\r\n") {
            break at + 4;
        }
        if received.len() > HEAD_LIMIT || client.read_buf(&mut received).await? == 0 {
            return Err(Failure::Failed);
        }
    };
    let head = String::from_utf8_lossy(&received[..end]).into_owned();
    let (request, headers) = head.split_once("\r\n").ok_or(Failure::Failed)?;
    let [method, target, version] = request.split(' ').collect::<Vec<_>>()[..] else {
        return Err(Failure::Failed);
    };
    let tunnel = method == "CONNECT";
    let url = if tunnel {
        Url::parse(&format!("https://{target}"))
    } else {
        Url::parse(target)
    }
    .map_err(|_| Failure::Failed)?;
    if !tunnel && url.scheme() != "http" {
        return Err(Failure::Refused("not an http(s) request".into()));
    }
    let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']).to_owned();
    let addresses = public_addresses(&host, url.port_or_known_default().unwrap_or(80)).await?;

    if let Some(proxy) = upstream.for_host(&host) {
        let port = proxy.port_or_known_default().unwrap_or(80);
        let name = proxy.host_str().unwrap_or_default().trim_matches(['[', ']']);
        let mut remote = connect(&tokio::net::lookup_host((name, port)).await?.collect::<Vec<_>>()).await?;
        // The request is already one for a proxy
        let login = if proxy.username().is_empty() {
            String::new()
        } else {
            let decoded = |part: &str| crate::support::url::rawurldecode(part);
            let login = format!(
                "{}:{}",
                decoded(proxy.username()),
                decoded(proxy.password().unwrap_or_default())
            );
            let login = crate::support::hash::base64_encode(login.as_bytes());
            format!("Proxy-Authorization: Basic {login}\r\n")
        };
        remote
            .write_all(format!("{request}\r\n{login}{headers}").as_bytes())
            .await?;
        remote.write_all(&received[end..]).await?;
        return Ok(remote);
    }

    let mut remote = connect(&addresses).await?;
    if tunnel {
        client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await?;
    } else {
        // What follows the host, as ffprobe wrote it
        let path = target
            .splitn(4, '/')
            .nth(3)
            .map_or_else(|| "/".to_owned(), |path| format!("/{path}"));
        let kept: String = headers
            .split_inclusive("\r\n")
            .filter(|line| !line.to_lowercase().starts_with("connection:"))
            .collect();
        remote
            .write_all(format!("{method} {path} {version}\r\nConnection: close\r\n{kept}").as_bytes())
            .await?;
    }
    remote.write_all(&received[end..]).await?;
    Ok(remote)
}

/// Every address of a host, none of them private.
async fn public_addresses(host: &str, port: u16) -> Result<Vec<std::net::SocketAddr>, Failure> {
    let addresses: Vec<_> = tokio::net::lookup_host((host, port)).await?.collect();
    if addresses.iter().any(|address| ip_is_private(address.ip())) {
        return Err(Failure::Refused(format!("{host} is on a private address")));
    }
    Ok(addresses)
}

async fn connect(addresses: &[std::net::SocketAddr]) -> Result<TcpStream, Failure> {
    for address in addresses {
        if let Ok(Ok(remote)) = laravel::task::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            return Ok(remote);
        }
    }
    Err(Failure::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One request through the guard, with the server's own proxy when given.
    async fn ask(request: &str, upstream: &Upstream) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        let (accepted, _) = listener.accept().await.unwrap();
        let mut answer = String::new();
        tokio::join!(serve(accepted, upstream), async {
            client.read_to_string(&mut answer).await.unwrap();
        });
        answer
    }

    #[tokio::test]
    async fn refuses_every_way_to_a_private_address() {
        for target in [
            "GET http://127.0.0.1:9/",
            "GET http://public@127.0.0.1:9/",
            "GET http://127.1:9/",
            "GET http://2130706433:9/",
            "GET http://localhost:9/",
            "GET http://[::ffff:127.0.0.1]:9/",
            "CONNECT 127.0.0.1:9",
            "CONNECT [::1]:9",
            "GET ftp://127.0.0.1:9/",
        ] {
            let request = format!("{target} HTTP/1.1\r\nHost: public.example\r\n\r\n");
            let answer = ask(&request, &Upstream::default()).await;
            assert!(answer.starts_with("HTTP/1.1 403"), "{target}: {answer}");
        }
    }

    /// The server's own proxy still carries what passes the check, and only that.
    #[tokio::test]
    async fn goes_through_the_servers_proxy() {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://user:p%40ss@{}", proxy.local_addr().unwrap());
        let upstream = Upstream::new(Some(&address), Some("direct.example, .lan"));
        assert!(upstream.for_host("direct.example").is_none());
        assert!(upstream.for_host("nas.lan").is_none());
        assert!(upstream.for_host("indirect.example").is_some());

        let answered = async {
            let (mut accepted, _) = proxy.accept().await.unwrap();
            let mut request = vec![0; 1024];
            let read = accepted.read(&mut request).await.unwrap();
            accepted.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").await.unwrap();
            String::from_utf8_lossy(&request[..read]).into_owned()
        };
        let request = "GET http://93.184.216.34/a?b HTTP/1.1\r\nHost: x\r\n\r\n";
        let (answer, sent) = tokio::join!(ask(request, &upstream), answered);
        assert!(answer.starts_with("HTTP/1.1 204"), "{answer}");
        assert!(sent.starts_with("GET http://93.184.216.34/a?b HTTP/1.1\r\n"), "{sent}");
        assert!(sent.contains("Proxy-Authorization: Basic dXNlcjpwQHNz\r\n"), "{sent}");

        let answer = ask("GET http://10.0.0.1/ HTTP/1.1\r\n\r\n", &upstream).await;
        assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
    }

    /// ffprobe itself has nowhere to go but the guard.
    #[tokio::test]
    async fn a_restricted_ffprobe_never_connects_itself() {
        let inside = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = inside.local_addr().unwrap();
        for url in [format!("http://{address}/"), format!("https://{address}/")] {
            let arguments = ["-v", "quiet", "-i", &url];
            let run = run(&arguments, false);
            tokio::select! {
                output = run => match output {
                    Ok(output) => assert!(!output.status.success()),
                    // ffprobe isn't installed
                    Err(error) => assert_eq!(error.kind(), io::ErrorKind::NotFound),
                },
                _ = inside.accept() => panic!("ffprobe reached {url}"),
            }
        }
    }
}

use super::{Call, LIMIT, Tool};
use anyhow::{Result, ensure};
use curl::easy::Easy;
use std::{sync::atomic::Ordering, time::Duration};

pub(super) const TOOL: Tool = Tool {
    name: "web_fetch",
    description: "Fetch a URL via HTTP GET, no redirects, up to 16 KiB.",
    fields: &[("url", "string", "Full HTTP or HTTPS URL")],
    requires_approval: true,
    run,
};

fn run(call: &Call<'_>) -> Result<String> {
    let url = call.field("url")?;
    ensure!(
        url.starts_with("https://") || url.starts_with("http://"),
        "仅支持 HTTP(S)"
    );
    let mut http = Easy::new();
    http.url(url)?;
    http.timeout(Duration::from_secs(20))?;
    http.progress(true)?;
    let mut body = Vec::new();
    let mut truncated = false;
    let result = {
        let mut t = http.transfer();
        t.progress_function(|_, _, _, _| !call.stop.load(Ordering::Relaxed))?;
        t.write_function(|data| {
            let n = data.len().min(LIMIT - body.len());
            body.extend_from_slice(&data[..n]);
            truncated = n < data.len();
            Ok(n)
        })?;
        t.perform()
    };
    if !truncated {
        result?;
    }
    Ok(format!(
        "HTTP {}\n{}{}",
        http.response_code()?,
        String::from_utf8_lossy(&body),
        if truncated { "… [截断]" } else { "" }
    ))
}

#[cfg(test)]
mod tests {
    use crate::tools::execute;
    use anyhow::Result;
    use serde_json::json;
    use std::{
        io::{Read, Write},
        path::Path,
        thread,
    };

    #[test]
    fn fetch_local_page() -> Result<()> {
        let server = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/", server.local_addr()?);
        let worker = thread::spawn(move || -> Result<()> {
            let (mut client, _) = server.accept()?;
            let mut buf = [0; 2048];
            let n = client.read(&mut buf)?;
            assert!(buf[..n].starts_with(b"GET / HTTP"));
            client.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")?;
            Ok(())
        });
        let text = execute(
            Path::new("."),
            "web_fetch",
            &json!({"url":url}),
            &false.into(),
            None,
        )?;
        assert_eq!(text, "HTTP 200\nhello");
        worker.join().unwrap()
    }
}

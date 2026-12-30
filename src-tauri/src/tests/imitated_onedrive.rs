//! An imitation of OneDrive on this computer, for tests with the real rclone. It can ask for pauses.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::storage::cloud::login::Login;

/// It has every file that somebody asks for, except those with `missing` in their name, and deletes all but those with
/// `refused`.
#[derive(Clone)]
pub(crate) struct ImitatedOneDrive {
    port: u16,
    /// The pause that the next request gets, in place of an answer.
    next_pause: Arc<Mutex<Option<Duration>>>,
    /// The names of the deleted files.
    deleted: Arc<Mutex<Vec<String>>>,
}

impl ImitatedOneDrive {
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let cloud = Self {
            port: listener.local_addr().unwrap().port(),
            next_pause: Arc::default(),
            deleted: Arc::default(),
        };
        let server = cloud.clone();
        // It ends with the test program.
        std::thread::spawn(move || {
            for connection in listener.incoming().flatten() {
                let server = server.clone();
                std::thread::spawn(move || server.answer(connection));
            }
        });
        cloud
    }

    pub(crate) fn login(&self) -> Login {
        let token = json!({ "access_token": "hidden", "token_type": "Bearer", "expiry": "2099-01-01T00:00:00Z" });
        let address = format!("http://127.0.0.1:{}", self.port);
        let settings = [
            ("drive_id", "drive"),
            ("drive_type", "personal"),
            ("tenant_url", &*address),
            ("token", &*token.to_string()),
        ];
        Login::new("onedrive", settings)
    }

    /// Answers the next request with "too many requests", and asks for this pause.
    pub(crate) fn ask_for_pause(&self, pause: Duration) {
        *self.next_pause.lock().unwrap() = Some(pause);
    }

    pub(crate) fn deleted(&self) -> Vec<String> {
        let mut deleted = self.deleted.lock().unwrap().clone();
        deleted.sort_unstable();
        deleted
    }

    /// Answers one request, and closes the connection.
    fn answer(&self, connection: TcpStream) -> Option<()> {
        let mut request = BufReader::new(connection.try_clone().ok()?);
        let mut first_line = String::new();
        request.read_line(&mut first_line).ok()?;
        let mut length = 0;
        loop {
            let mut header = String::new();
            request.read_line(&mut header).ok()?;
            if header.trim().is_empty() {
                break;
            }
            if let Some(value) = header.to_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().ok()?;
            }
        }
        let mut body = vec![0; length];
        request.read_exact(&mut body).ok()?;

        let mut words = first_line.split(' ');
        let (method, path) = (words.next()?, words.next()?);
        let name = path.split('?').next()?.trim_end_matches(':');
        let name = name.rsplit('/').next()?.replace("%21", "!");
        let name = name.trim_start_matches("id!");
        let (status, headers, body) = self.answer_to(method, name);
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let answer = format!(
            "HTTP/1.1 {status}\r\n{headers}Connection: close\r\nContent-Type: application/json\r\nContent-Length: \
             {}\r\n\r\n{body}",
            body.len()
        );
        (&connection).write_all(answer.as_bytes()).ok()
    }

    fn answer_to(&self, method: &str, name: &str) -> (&'static str, String, Value) {
        let error = |code: &str| json!({ "error": { "code": code, "message": "imitated" } });
        if let Some(pause) = self.next_pause.lock().unwrap().take() {
            let headers = format!("Retry-After: {}\r\n", pause.as_secs());
            return (
                "429 Too Many Requests",
                headers,
                error("activityLimitReached"),
            );
        }
        if name.contains("missing") {
            return ("404 Not Found", String::new(), error("itemNotFound"));
        }
        if method == "DELETE" {
            if name.contains("refused") {
                return ("400 Bad Request", String::new(), error("invalidRequest"));
            }
            self.deleted.lock().unwrap().push(name.to_owned());
            return ("204 No Content", String::new(), Value::Null);
        }
        let time = "2026-01-01T00:00:00Z";
        let mut item = json!({
            "id": format!("id!{name}"), "name": name, "size": 3, "lastModifiedDateTime": time,
            "fileSystemInfo": { "lastModifiedDateTime": time },
            "parentReference": { "driveId": "drive", "id": "id!root" },
        });
        if name.ends_with(".blob") {
            item["file"] = json!({ "mimeType": "x", "hashes": {} });
        } else {
            item["folder"] = json!({ "childCount": 1 });
        }
        ("200 OK", String::new(), item)
    }
}

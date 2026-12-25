use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use tiny_http::{Header, Method, Request, Response, Server};

mod codec;
mod fields;
mod json;
mod model;
mod packed;
mod png;
mod records;
mod repeat;
mod vocab;
mod words;

fn send(req: Request, status: u16, mime: &str, data: Vec<u8>) {
    let mut res = Response::from_data(data).with_status_code(status);
    for (key,value) in [ ("Content-Type",mime),("Cache-Control","no-store"), ("Access-Control-Allow-Origin","*"), ("Access-Control-Allow-Methods","GET, POST, OPTIONS"), ("Access-Control-Allow-Headers","Authorization, Content-Type, X-Arena-Run, X-Arena-File, X-Arena-Size, X-Arena-Mode, X-Arena-Spec, X-Arena-Seq"),("Access-Control-Allow-Private-Network","true")] {
        res.add_header(Header::from_bytes(key,value).unwrap());
    }
    let _ = req.respond(res);
}
fn error(req: Request, status: u16, code: &str, msg: &str) {
    send(
        req,
        status,
        "application/json",
        format!(r#"{{"error":{{"code":"{code}","message":"{msg}"}}}}"#).into_bytes(),
    );
}
static BUSY: AtomicBool = AtomicBool::new(false);
struct Slot;
impl Drop for Slot {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release)
    }
}

fn process(mut req: Request, compress: bool) {
    let _slot = Slot;
    let limit = codec::LIMIT + if compress { 0 } else { codec::HEADER };
    let mut data = Vec::with_capacity(req.body_length().unwrap_or(0).min(limit));
    if req
        .as_reader()
        .take(limit as u64 + 1)
        .read_to_end(&mut data)
        .is_err()
    {
        return error(req, 400, "read_error", "Ошибка чтения");
    }
    if data.len() > limit {
        return error(req, 413, "too_large", "Превышен лимит 100 МиБ");
    }
    let result = if compress {
        Some(codec::pack(&data))
    } else {
        codec::unpack(&data)
    };
    drop(data);
    drop(_slot);
    match result {
        Some(out) => send(req, 200, "application/octet-stream", out),
        None => error(
            req,
            400,
            "bad_archive",
            "Архив повреждён или имеет другой формат",
        ),
    }
}
fn main() {
    let port = std::env::var("PORT").unwrap_or("8080".into());
    let server = Server::http(format!("0.0.0.0:{port}")).unwrap();
    println!("http://localhost:{port}");
    for req in server.incoming_requests() {
        match (req.method(), req.url()) {
            (Method::Options, _) => send(req, 204, "text/plain", vec![]),
            (Method::Get, "/") => send(
                req,
                200,
                "text/html; charset=utf-8",
                include_bytes!("../public/index.html").to_vec(),
            ),
            (Method::Get, "/favicon.svg") => send(
                req,
                200,
                "image/svg+xml",
                include_bytes!("../public/favicon.svg").to_vec(),
            ),
            (Method::Get, "/style.css") => send(
                req,
                200,
                "text/css; charset=utf-8",
                include_bytes!("../public/style.css").to_vec(),
            ),
            (Method::Get, "/app.js") => send(
                req,
                200,
                "text/javascript; charset=utf-8",
                include_bytes!("../public/app.js").to_vec(),
            ),
            (Method::Get, "/fonts/handjet-medium-500.ttf") => send(
                req,
                200,
                "font/ttf",
                include_bytes!("../public/fonts/handjet-medium-500.ttf").to_vec(),
            ),
            (Method::Get, "/fonts/handjet-semibold-600.ttf") => send(
                req,
                200,
                "font/ttf",
                include_bytes!("../public/fonts/handjet-semibold-600.ttf").to_vec(),
            ),
            (Method::Get, "/fonts/handjet-bold-700.ttf") => send(
                req,
                200,
                "font/ttf",
                include_bytes!("../public/fonts/handjet-bold-700.ttf").to_vec(),
            ),
            (Method::Get, "/v1/health") => {
                send(req, 200, "application/json", br#"{"status":"ok"}"#.to_vec())
            }
            (Method::Post, "/v1/compress" | "/v1/decompress") => {
                let compress = req.url() == "/v1/compress";
                if BUSY.swap(true, Ordering::Acquire) {
                    error(req, 503, "busy", "Сервис занят, повторите позже")
                } else {
                    std::thread::spawn(move || process(req, compress));
                }
            }
            _ => error(req, 404, "not_found", "Нет такого метода"),
        }
    }
}

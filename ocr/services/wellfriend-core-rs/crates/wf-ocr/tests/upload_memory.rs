//! Peak memory of reading a 50 MB multipart upload (no database): the body
//! arrives in 64 KiB frames, as from the network, and the bytes allocated
//! on top of what was held before the read are measured with a counting
//! allocator. The upload is held once (the request body, with the file a
//! slice of it), never copied out by the multipart parser or gathered
//! frame by frame and then copied together.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, header};
use bytes::Bytes;

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let now = CURRENT.fetch_add(layout.size(), Ordering::SeqCst) + layout.size();
            PEAK.fetch_max(now, Ordering::SeqCst);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::SeqCst);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // Counted as a new block and then the old one freed: a move is a
        // moment when both are held.
        let moved = unsafe { System.realloc(pointer, layout, size) };
        if !moved.is_null() {
            let now = CURRENT.fetch_add(size, Ordering::SeqCst) + size;
            PEAK.fetch_max(now, Ordering::SeqCst);
            CURRENT.fetch_sub(layout.size(), Ordering::SeqCst);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MB: usize = 1024 * 1024;
const FRAME: usize = 64 * 1024;

#[tokio::test(flavor = "current_thread")]
async fn a_50_mb_upload_is_held_once_while_it_is_read() {
    let file_size = 50 * MB;
    let head = b"--zz9\r\nContent-Disposition: form-data; name=\"options\"\r\n\r\n{\"mode\":\"read\"}\r\n--zz9\r\nContent-Disposition: form-data; name=\"file\"; filename=\"scan.pdf\"\r\nContent-Type: application/pdf\r\n\r\n".to_vec();
    let tail = b"\r\n--zz9--\r\n".to_vec();
    let total = head.len() + file_size + tail.len();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("multipart/form-data; boundary=zz9"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(total));
    // Each frame is made only when the reader asks for it, as a socket would.
    let frames = futures_util::stream::unfold(0_usize, move |sent| {
        let (head, tail) = (head.clone(), tail.clone());
        async move {
            if sent >= total {
                return None;
            }
            let length = FRAME.min(total - sent);
            let frame: Vec<u8> = (sent..sent + length)
                .map(|at| {
                    if at < head.len() {
                        head[at]
                    } else if at >= total - tail.len() {
                        tail[at - (total - tail.len())]
                    } else if at - head.len() < 8 {
                        b"%PDF-1.7"[at - head.len()]
                    } else {
                        b'x'
                    }
                })
                .collect();
            Some((Ok::<_, std::io::Error>(Bytes::from(frame)), sent + length))
        }
    });
    let body = Body::from_stream(frames);
    let before = CURRENT.load(Ordering::SeqCst);
    PEAK.store(before, Ordering::SeqCst);
    let request = wf_ocr::upload::read_job_request(&headers, body, file_size)
        .await
        .expect("the upload is read");
    let peak = PEAK.load(Ordering::SeqCst) - before;
    let file = request.file.expect("a file");
    assert_eq!(file.bytes.len(), file_size);
    assert_eq!(file.media_type, "application/pdf");
    assert_eq!(request.options["mode"], "read");
    eprintln!(
        "peak while reading a {} MB upload: {:.1} MB",
        file_size / MB,
        peak as f64 / MB as f64
    );
    assert!(
        peak < file_size + file_size / 5,
        "a {file_size}-byte upload peaked at {peak} bytes: it was held more than once"
    );
}

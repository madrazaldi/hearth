//! Pictures the engine hands over as `data:` URLs (avatars, link previews),
//! decoded into images GPUI can paint. Decoding (base64, and for an animation's
//! resting frame a full decode and PNG encode) runs on a background thread:
//! painting finds a picture missing, queues it, and draws a placeholder until
//! the host hands the result back with [`Images::finish`].

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use gpui_kit::{Image, ImageFormat, ImageSource};
use hearth_model::media::ByteLru;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::sync::Arc;

/// Enough for a screenful of avatars and previews with room to scroll back.
const MAX_ENTRIES: usize = 400;
/// Encoded bytes kept, least recently painted first out.
const MAX_BYTES: usize = 48 * 1024 * 1024;

/// Something a view found missing while painting, to be requested from the model.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ask {
    Avatar(String),
    Preview(String),
}

/// A picture to decode off the main thread.
pub struct Job {
    pub key: String,
    data: String,
    /// The resting first frame of an animation rather than the picture itself.
    still: bool,
}

impl Job {
    /// The slow part, for a background thread.
    pub fn run(&self) -> Option<Image> {
        if self.still { still_frame(&self.data) } else { decode(&self.data) }
    }
}

pub struct Images {
    /// A URL that does not decode is remembered too, as `None`.
    cache: RefCell<ByteLru<Option<Arc<Image>>>>,
    /// Keys queued or being decoded, so each is decoded once.
    decoding: RefCell<HashSet<String>>,
    jobs: RefCell<Vec<Job>>,
    /// Only what is waiting for the next flush: once requested, the model tracks
    /// loading and failures, and asks again after its cache drops an entry.
    queue: RefCell<Vec<Ask>>,
    /// Counts finished decodes: the model does not see them, so the message list goes by this too.
    ready: Cell<u64>,
}

impl Default for Images {
    fn default() -> Self {
        Images::with_budget(MAX_ENTRIES, MAX_BYTES)
    }
}

impl Images {
    pub fn with_budget(max_entries: usize, max_bytes: usize) -> Self {
        Images {
            cache: RefCell::new(ByteLru::new(max_entries, max_bytes)),
            decoding: RefCell::default(),
            jobs: RefCell::default(),
            queue: RefCell::default(),
            ready: Cell::new(0),
        }
    }

    /// Note that `url` is wanted. True when it was not queued yet, when the caller should flush the queue.
    pub fn ask(&self, ask: Ask) -> bool {
        let mut queue = self.queue.borrow_mut();
        if queue.contains(&ask) {
            return false;
        }
        queue.push(ask);
        true
    }

    /// Whether anything is waiting to be requested or decoded.
    pub fn pending(&self) -> bool {
        !self.queue.borrow().is_empty() || !self.jobs.borrow().is_empty()
    }

    pub fn take_asks(&self) -> Vec<Ask> {
        std::mem::take(&mut *self.queue.borrow_mut())
    }

    /// The decodes painting asked for since the last call.
    pub fn take_jobs(&self) -> Vec<Job> {
        std::mem::take(&mut *self.jobs.borrow_mut())
    }

    /// Remember what decoding `key` gave.
    pub fn finish(&self, key: &str, image: Option<Image>) {
        self.decoding.borrow_mut().remove(key);
        let bytes = image.as_ref().map_or(0, |i| i.bytes.len()) + key.len();
        self.cache.borrow_mut().set(key, image.map(Arc::new), bytes);
        self.ready.set(self.ready.get() + 1);
    }

    /// How many decodes have finished.
    pub fn ready(&self) -> u64 {
        self.ready.get()
    }

    fn lookup(&self, key: String, data_url: &str, still: bool) -> Option<ImageSource> {
        if let Some(found) = self.cache.borrow().get(&key) {
            return found.clone().map(ImageSource::Image);
        }
        if self.decoding.borrow_mut().insert(key.clone()) {
            self.jobs.borrow_mut().push(Job { key, data: data_url.to_string(), still });
        }
        None
    }

    /// The resting first frame of the animation at `data_url`, remembered under `key`;
    /// `None` until it has been decoded.
    pub fn still(&self, key: &str, data_url: &str) -> Option<ImageSource> {
        self.lookup(format!("still:{key}"), data_url, true)
    }

    /// The image for `data_url`, remembered under `key` (the request's URL, which is
    /// cheap to hash, unlike the data); `None` until it has been decoded, or when it does not.
    pub fn get(&self, key: &str, data_url: &str) -> Option<ImageSource> {
        self.lookup(key.to_string(), data_url, false)
    }

    /// Whether `key` was decoded, whatever came of it.
    pub fn settled(&self, key: &str) -> bool {
        self.cache.borrow().has(key)
    }
}

/// The first frame of an animated image as a PNG, so an animation can rest until it is hovered.
pub fn still_frame(data_url: &str) -> Option<Image> {
    let image = decode(data_url)?;
    let format = match image.format {
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Webp => image::ImageFormat::WebP,
        ImageFormat::Png => image::ImageFormat::Png,
        _ => return None,
    };
    let first = image::load_from_memory_with_format(&image.bytes, format).ok()?;
    let mut png = std::io::Cursor::new(Vec::new());
    first.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(Image::from_bytes(ImageFormat::Png, png.into_inner()))
}

/// `data:image/png;base64,...` into an image. Anything but base64 is refused.
pub fn decode(data_url: &str) -> Option<Image> {
    let rest = data_url.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    let format = match mime {
        "image/png" => ImageFormat::Png,
        "image/jpeg" | "image/jpg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        "image/bmp" => ImageFormat::Bmp,
        "image/svg+xml" => ImageFormat::Svg,
        _ => return None,
    };
    let bytes = STANDARD.decode(payload.trim()).ok()?;
    Some(Image::from_bytes(format, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1x1 PNG.
    const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

    #[test]
    fn decodes_a_base64_png() {
        assert!(decode(PNG).is_some());
        assert!(decode("data:text/plain;base64,aGk=").is_none());
        assert!(decode("data:image/png,raw").is_none());
        assert!(decode("https://example.com/a.png").is_none());
    }

    /// A two-frame GIF, red then blue, 2x2.
    fn gif_data_url() -> String {
        use image::{Delay, Frame, RgbaImage, codecs::gif::GifEncoder};
        let mut bytes = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut bytes);
            for color in [[255, 0, 0, 255], [0, 0, 255, 255]] {
                let frame = Frame::from_parts(RgbaImage::from_pixel(2, 2, image::Rgba(color)), 0, 0, Delay::from_numer_denom_ms(100, 1));
                enc.encode_frame(frame).unwrap();
            }
        }
        format!("data:image/gif;base64,{}", STANDARD.encode(bytes))
    }

    #[test]
    fn an_animation_rests_on_its_first_frame() {
        let url = gif_data_url();
        let still = still_frame(&url).expect("decodes the first frame");
        assert_eq!(still.format, ImageFormat::Png, "re-encoded as a still picture");
        let px = image::load_from_memory(&still.bytes).unwrap().to_rgba8();
        assert_eq!(px.get_pixel(0, 0).0[..3], [255, 0, 0], "the first frame, not the last");
        let images = Images::default();
        assert!(images.still("k", &url).is_none() && images.get("k", &url).is_none(), "nothing is decoded while painting");
        drain(&images);
        assert!(images.still("k", &url).is_some());
        assert!(images.get("k", &url).is_some(), "the animation itself is kept apart from its still");
    }

    /// What the host does with the queued decodes, here on the same thread.
    fn drain(images: &Images) -> usize {
        let jobs = images.take_jobs();
        for job in &jobs {
            images.finish(&job.key, job.run());
        }
        jobs.len()
    }

    #[test]
    fn decodes_once_and_off_the_paint() {
        let images = Images::default();
        assert!(images.get("k", PNG).is_none());
        assert!(images.get("k", PNG).is_none());
        assert!(images.pending(), "the decode waits for the host");
        assert_eq!(drain(&images), 1, "asked twice, decoded once");
        assert!(!images.pending());
        assert!(images.get("k", PNG).is_some());
        assert_eq!(drain(&images), 0);
    }

    #[test]
    fn keeps_what_was_painted_last_within_the_byte_budget() {
        // Room for two of these pictures.
        let size = decode(PNG).unwrap().bytes.len() + 1;
        let images = Images::with_budget(100, size * 2);
        for k in ["a", "b"] {
            images.get(k, PNG);
        }
        drain(&images);
        assert!(images.get("a", PNG).is_some(), "painting a counts as a use");
        images.get("c", PNG);
        drain(&images);
        assert!(images.settled("a") && images.settled("c"));
        assert!(!images.settled("b"), "the least recently painted went");
    }

    #[test]
    fn a_picture_can_be_asked_for_again_after_the_queue_was_flushed() {
        // The model's cache may drop it later; it decides whether to fetch again.
        let images = Images::default();
        let ask = Ask::Preview("https://a.example/".into());
        assert!(images.ask(ask.clone()));
        assert!(!images.ask(ask.clone()), "queued once per flush");
        assert_eq!(images.take_asks(), std::slice::from_ref(&ask));
        assert!(images.ask(ask));
    }

    #[test]
    fn remembers_by_key() {
        let images = Images::default();
        images.get("k", "data:image/png;base64,!!!");
        drain(&images);
        assert!(images.settled("k"));
        // The answer is cached, even though the data differs now.
        assert!(images.get("k", PNG).is_none());
        images.get("other", PNG);
        drain(&images);
        assert!(images.get("other", PNG).is_some());
    }
}

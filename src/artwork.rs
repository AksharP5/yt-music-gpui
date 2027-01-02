use crate::catalog::{Replies, larger_cover, send_read, temporary_failure};
use gpui::{Pixels, RenderImage, Size};
use image::{AnimationDecoder, ImageDecoder};
use sha1::{Digest, Sha1};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, LazyLock, Mutex, OnceLock, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

const CACHE_ENTRIES: usize = 512;
const REQUEST_QUEUE_CAPACITY: usize = 64;
const DISK_BYTES: u64 = 256 * 1024 * 1024;
/// Evict down to ~85% of [`DISK_BYTES`] when the disk cap is exceeded so
/// subsequent writes do not re-sort the full index on every write.
const DISK_EVICT_TARGET_BYTES: u64 = 220 * 1024 * 1024;
const DOWNLOAD_BYTES: u64 = 4 * 1024 * 1024;
const DISK_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const DISK_MTIME_REFRESH: Duration = Duration::from_secs(60 * 60);
/// Decoded artwork kept on a 1x display. Images decode to device pixels, so a display with
/// `scale` device pixels per logical pixel keeps scale² as much. Less would evict art still on
/// screen: Home on a 2560x1440 window at 2x shows about 46 MiB, and reloaded it in a loop.
const CACHE_BYTES: usize = 40 * 1024 * 1024;
const ANIMATION_BYTES: usize = 16 * 1024 * 1024;
const ANIMATION_FRAMES: usize = 256;
const WORKERS: usize = 16;
/// Covers below the page leave some workers free for the ones that scroll into view.
const NEARBY_DOWNLOADS: usize = 12;
const REPLAY_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a cover that failed waits before it is downloaded again.
const RETRY_DELAY: Duration = Duration::from_secs(30);
const LONGEST_RETRY_DELAY: Duration = Duration::from_secs(120);
#[cfg(any(target_os = "macos", windows))]
const SQUARE_TIMEOUT: Duration = Duration::from_secs(6);
// The workers share one client, and so one HTTP/2 connection and TLS handshake
// per image host. Streams are cheap on that connection, so 16 workers load a page
// of artwork faster than 8 without opening more sockets; 24 and 32 were no faster.
static CLIENT: LazyLock<Option<reqwest::blocking::Client>> = LazyLock::new(|| {
    crate::catalog::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
        .build()
        .ok()
});
/// Device-pixel sizes that downloads and decodes step up to. GPUI samples
/// textures without mipmaps, so an image drawn at under half its pixel size
/// aliases; the steps keep that ratio under 1.5 while a window resize reuses
/// the same image until it crosses a step.
const STEPS: [u32; 13] = [
    32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536, 2048,
];
const WASH: u32 = 64;
/// The longest side that is downloaded or decoded.
const MAX_SIDE: u32 = 4096;
/// How far a smaller loaded size may be stretched while the shown size loads.
/// Adjacent steps differ by no more, so a window resize keeps its art.
const MAX_STAND_IN_STRETCH: f32 = 1.5;
/// The widest fixed-size video still the catalog lists (`hqdefault`).
const LISTED_STILL_WIDTH: u32 = 480;
/// The width of the smaller copy the catalog lists of a podcast's cover.
const LISTED_COVER_WIDTH: u32 = 226;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Resolution {
    /// Enough device pixels to cover this box; a zero side is unconstrained.
    Cover { width: u32, height: u32 },
    Comment {
        width: u32,
        height: u32,
        animation_bytes: usize,
    },
    /// A small, heavily blurred copy that GPUI stretches into a page wash.
    Wash,
}

impl Resolution {
    fn cover(size: Size<Pixels>, scale: f32) -> Self {
        let step = |length: Pixels| {
            let pixels = f32::from(length) * scale;
            if pixels <= 0. {
                return 0;
            }
            STEPS
                .into_iter()
                .find(|step| *step as f32 >= pixels)
                .unwrap_or(STEPS[STEPS.len() - 1])
        };
        Self::Cover {
            width: step(size.width),
            height: step(size.height),
        }
    }

    fn comment(size: Size<Pixels>, scale: f32, animation_count: usize) -> Self {
        let device_pixels = |length: Pixels| (f32::from(length) * scale).ceil() as u32;
        // Reserve a fifth of the cache for the player and avatars. Bucket the count so
        // appending replies rarely invalidates the clips already playing. A 4K panel can
        // show about ten full-height attachments, including the list's overdraw.
        let animation_bytes = if animation_count == 0 {
            0
        } else {
            let slots = animation_count.min(16).next_power_of_two();
            (cache_budget(scale) * 4 / 5 / slots).min(ANIMATION_BYTES)
        };
        Self::Comment {
            width: device_pixels(size.width),
            height: device_pixels(size.height),
            animation_bytes,
        }
    }

    fn needs_larger_still(self) -> bool {
        let (width, height) = self.box_size();
        width.max(height * 16 / 9) > LISTED_STILL_WIDTH
    }

    fn box_size(self) -> (u32, u32) {
        match self {
            Self::Cover { width, height } | Self::Comment { width, height, .. } => (width, height),
            Self::Wash => (WASH, WASH),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct ArtworkRequest {
    url: String,
    resolution: Resolution,
}

struct QueuedArtwork {
    request: ArtworkRequest,
    source: Option<Arc<RenderImage>>,
}

pub struct LoadedArtwork {
    request: ArtworkRequest,
    image: anyhow::Result<Arc<RenderImage>>,
}

impl LoadedArtwork {
    pub fn url(&self) -> &str {
        &self.request.url
    }

    pub fn is_wash(&self) -> bool {
        matches!(self.request.resolution, Resolution::Wash)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pending {
    Visible,
    Nearby,
}

struct RequestQueueState {
    items: VecDeque<QueuedArtwork>,
    closed: bool,
}

/// Bounded LIFO request queue so newly visible rows supersede stale off-screen rows
/// during rapid scrolling while bounding queued work.
struct RequestQueue {
    state: Mutex<RequestQueueState>,
    available: Condvar,
}

impl RequestQueue {
    fn new() -> Self {
        Self {
            state: Mutex::new(RequestQueueState {
                items: VecDeque::with_capacity(REQUEST_QUEUE_CAPACITY),
                closed: false,
            }),
            available: Condvar::new(),
        }
    }

    fn len(&self) -> usize {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.items.len()
    }

    /// Returns the request it dropped to make room.
    fn push(
        &self,
        request: ArtworkRequest,
        source: Option<Arc<RenderImage>>,
    ) -> Option<ArtworkRequest> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let evicted = if state.items.len() >= REQUEST_QUEUE_CAPACITY {
            state.items.pop_front().map(|queued| queued.request)
        } else {
            None
        };
        state.items.push_back(QueuedArtwork { request, source });
        self.available.notify_one();
        evicted
    }

    // A row can return to view after a quick scroll in the opposite direction.
    fn revisit(&self, request: &ArtworkRequest) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let pending = &mut state.items;
        if let Some(index) = pending
            .iter()
            .rposition(|queued| &queued.request == request)
            && index + 1 != pending.len()
            && let Some(queued) = pending.remove(index)
        {
            pending.push_back(queued);
        }
    }

    fn pop_blocking(&self, idle: &AtomicUsize) -> Option<QueuedArtwork> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(queued) = state.items.pop_back() {
                return Some(queued);
            }
            if state.closed {
                return None;
            }
            idle.fetch_add(1, Ordering::AcqRel);
            state = self
                .available
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            idle.fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn clear(&self) -> Vec<ArtworkRequest> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.items.drain(..).map(|queued| queued.request).collect()
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        state.items.clear();
        self.available.notify_all();
    }

    #[cfg(test)]
    fn try_pop(&self) -> Option<ArtworkRequest> {
        self.try_pop_queued().map(|queued| queued.request)
    }

    #[cfg(test)]
    fn try_pop_queued(&self) -> Option<QueuedArtwork> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .items
            .pop_back()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

struct WorkerPool {
    disk: Arc<OnceLock<DiskCache>>,
    results: async_channel::Sender<LoadedArtwork>,
    spawned: usize,
    idle: Arc<AtomicUsize>,
}

impl WorkerPool {
    fn has_idle_worker(&self, queue: &RequestQueue) -> bool {
        self.idle.load(Ordering::Acquire) > queue.len()
    }
}

pub enum PinnedCover {
    Player,
    Avatar,
}

pub struct Artwork {
    queue: Arc<RequestQueue>,
    pool: Option<WorkerPool>,
    pending: HashMap<ArtworkRequest, Pending>,
    cache: HashMap<String, HashMap<Resolution, CachedArtwork>>,
    // GPUI can replay the player and header without looking up their images
    // again. Reusing either atlas slot would paint an unrelated cover there.
    pinned: [Option<gpui::ImageId>; 2],
    cache_entries: usize,
    cache_bytes: usize,
    next_use: u64,
    scale: f32,
}

impl Drop for Artwork {
    fn drop(&mut self) {
        self.queue.close();
        if let Some(pool) = &self.pool {
            pool.results.close();
        }
    }
}

enum CachedArtwork {
    Loaded {
        image: Arc<RenderImage>,
        bytes: usize,
        last_used: u64,
    },
    Failed {
        delay: Duration,
        retry_at: Instant,
        last_used: u64,
    },
}

impl CachedArtwork {
    fn last_used(&self) -> u64 {
        match self {
            Self::Loaded { last_used, .. } | Self::Failed { last_used, .. } => *last_used,
        }
    }
}

fn cache_budget(scale: f32) -> usize {
    (CACHE_BYTES as f32 * scale.max(1.).powi(2)) as usize
}

impl Artwork {
    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn is_idle(&self) -> bool {
        self.pending.is_empty()
    }

    /// The device-pixel boxes `url` has been requested at.
    #[cfg(test)]
    #[cfg(unix)]
    pub(crate) fn requested_sizes(&self, url: &str) -> Vec<(u32, u32)> {
        let cached = self.cache.get(url).into_iter().flat_map(HashMap::keys);
        let pending = self.pending.keys().filter(|request| request.url == url);
        cached
            .chain(pending.map(|request| &request.resolution))
            .map(|resolution| resolution.box_size())
            .collect()
    }

    pub fn new() -> (Self, async_channel::Receiver<LoadedArtwork>) {
        let queue = Arc::new(RequestQueue::new());
        let (results, loaded) = async_channel::bounded(WORKERS);
        (
            Self {
                queue,
                pool: Some(WorkerPool {
                    disk: Arc::new(OnceLock::new()),
                    results,
                    spawned: 0,
                    idle: Arc::new(AtomicUsize::new(0)),
                }),
                pending: HashMap::new(),
                cache: HashMap::new(),
                pinned: [None; 2],
                cache_entries: 0,
                cache_bytes: 0,
                next_use: 0,
                scale: 1.,
            },
            loaded,
        )
    }

    /// Spawn an artwork worker on demand up to [`WORKERS`] when every idle worker
    /// already has a queued request to wake for. Returns false only if no workers exist and spawning
    /// the first worker failed.
    fn ensure_worker(&mut self) -> bool {
        let Some(pool) = &mut self.pool else {
            return true;
        };
        if pool.spawned >= WORKERS {
            return true;
        }
        if pool.has_idle_worker(&self.queue) {
            return true;
        }
        let worker_index = pool.spawned;
        let disk = pool.disk.clone();
        let queue = self.queue.clone();
        let results = pool.results.clone();
        let idle = pool.idle.clone();
        if thread::Builder::new()
            .name(format!("artwork-{worker_index}"))
            .spawn(move || {
                while let Some(queued) = queue.pop_blocking(&idle) {
                    let image = queued
                        .source
                        .as_deref()
                        .and_then(|source| derive_from_loaded(source, queued.request.resolution))
                        .map(Ok)
                        .unwrap_or_else(|| {
                            let disk = disk.get_or_init(|| {
                                DiskCache::new(
                                    crate::dirs::cache().map(|cache| cache.join("artwork")),
                                )
                            });
                            load(|| CLIENT.as_ref(), &queued.request, disk)
                        })
                        .map(Arc::new);
                    if results
                        .send_blocking(LoadedArtwork {
                            request: queued.request,
                            image,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .is_ok()
        {
            pool.spawned += 1;
        }
        pool.spawned > 0
    }

    /// The window's device pixels per logical pixel, used to size every image.
    pub fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
    }

    pub fn get_pinned(
        &mut self,
        slot: PinnedCover,
        url: Option<&str>,
        size: Size<Pixels>,
    ) -> Option<Arc<RenderImage>> {
        let image = url.and_then(|url| self.get(url, size));
        self.pinned[slot as usize] = image.as_ref().map(|image| image.id);
        image
    }

    /// Artwork with enough pixels to cover `size` (logical pixels) on this
    /// display. A zero side is unconstrained. Until that size loads, the
    /// largest cached cover that stays sharp at this scale stands in.
    pub fn get(&mut self, url: &str, size: Size<Pixels>) -> Option<Arc<RenderImage>> {
        let resolution = Resolution::cover(size, self.scale);
        self.get_resolution(url, resolution).or_else(|| {
            let sharp = |length: Pixels, pixels: i32| {
                f32::from(length) * self.scale <= pixels as f32 * MAX_STAND_IN_STRETCH
            };
            self.cache
                .get(url)?
                .iter()
                .filter_map(|(resolution, cached)| {
                    let CachedArtwork::Loaded { image, bytes, .. } = cached else {
                        return None;
                    };
                    let pixels = image.size(0);
                    (matches!(resolution, Resolution::Cover { .. })
                        && sharp(size.width, pixels.width.0)
                        && sharp(size.height, pixels.height.0))
                    .then_some((bytes, image))
                })
                .max_by_key(|(bytes, _)| *bytes)
                .map(|(_, image)| image.clone())
        })
    }

    /// The blurred wash behind album and playlist headers, made once at decode
    /// time so drawing it costs one stretched texture per frame.
    pub fn get_wash(&mut self, url: &str) -> Option<Arc<RenderImage>> {
        self.get_resolution(url, Resolution::Wash)
    }

    pub fn get_comment_image(
        &mut self,
        url: &str,
        size: Size<Pixels>,
        animation_count: usize,
    ) -> Option<Arc<RenderImage>> {
        let resolution = Resolution::comment(size, self.scale, animation_count);
        self.get_resolution(url, resolution).or_else(|| {
            // Opening replies can change how much memory each clip gets. Keep the old
            // frames on screen until the worker finishes the new size.
            self.cache.get(url)?.iter().find_map(|entry| match entry {
                (Resolution::Comment { .. }, CachedArtwork::Loaded { image, .. }) => {
                    Some(image.clone())
                }
                _ => None,
            })
        })
    }

    /// Loads a cover that is about to scroll into view, when a worker has nothing better to do.
    pub fn preload(&mut self, url: &str, size: Size<Pixels>) {
        let resolution = Resolution::cover(size, self.scale);
        if self
            .cache
            .get(url)
            .is_some_and(|sizes| sizes.contains_key(&resolution))
            || self
                .pool
                .as_ref()
                .is_none_or(|pool| !pool.has_idle_worker(&self.queue))
            || self
                .pending
                .values()
                .filter(|kind| **kind == Pending::Nearby)
                .count()
                >= NEARBY_DOWNLOADS
        {
            return;
        }
        let request = ArtworkRequest {
            url: url.to_owned(),
            resolution,
        };
        if !self.pending.contains_key(&request) {
            self.enqueue(request, Pending::Nearby);
        }
    }

    /// Smallest already-decoded single-frame cover for `url` large enough to
    /// downscale (or blur for a wash) into `resolution` without another download.
    fn loaded_mip_source(&self, url: &str, resolution: Resolution) -> Option<Arc<RenderImage>> {
        if matches!(resolution, Resolution::Comment { .. }) {
            return None;
        }
        let (target_w, target_h) = resolution.box_size();
        if target_w == 0 && target_h == 0 {
            return None;
        }
        self.cache
            .get(url)?
            .iter()
            .filter_map(|(cached_res, cached)| {
                if !matches!(cached_res, Resolution::Cover { .. }) {
                    return None;
                }
                let CachedArtwork::Loaded { image, .. } = cached else {
                    return None;
                };
                if image.frame_count() != 1 {
                    return None;
                }
                let size = image.size(0);
                let src_w = u32::try_from(size.width.0).ok()?;
                let src_h = u32::try_from(size.height.0).ok()?;
                (src_w >= target_w && src_h >= target_h)
                    .then_some((u64::from(src_w) * u64::from(src_h), image))
            })
            .min_by_key(|(area, _)| *area)
            .map(|(_, image)| image.clone())
    }

    fn enqueue(&mut self, request: ArtworkRequest, kind: Pending) {
        let source = self.loaded_mip_source(&request.url, request.resolution);
        if let Some(evicted) = self.queue.push(request.clone(), source) {
            self.pending.remove(&evicted);
        }
        self.pending.insert(request, kind);
    }

    fn get_resolution(&mut self, url: &str, resolution: Resolution) -> Option<Arc<RenderImage>> {
        if let Some(cached) = self
            .cache
            .get_mut(url)
            .and_then(|sizes| sizes.get_mut(&resolution))
        {
            match cached {
                CachedArtwork::Loaded {
                    image, last_used, ..
                } => {
                    self.next_use += 1;
                    *last_used = self.next_use;
                    return Some(image.clone());
                }
                CachedArtwork::Failed {
                    retry_at,
                    last_used,
                    ..
                } if *retry_at > Instant::now() => {
                    self.next_use += 1;
                    *last_used = self.next_use;
                    return None;
                }
                // Stays until its retry ends, so that another failure waits longer.
                CachedArtwork::Failed { .. } => {}
            }
        }
        let request = ArtworkRequest {
            url: url.to_owned(),
            resolution,
        };
        if let Some(pending) = self.pending.get_mut(&request) {
            self.queue.revisit(&request);
            *pending = Pending::Visible;
        } else if self.ensure_worker() {
            self.enqueue(request, Pending::Visible);
        }
        None
    }

    pub fn cancel_pending(&mut self) {
        for request in self.queue.clear() {
            self.pending.remove(&request);
        }
    }

    /// Drops the decoded images. The downloads stay on disk, so they show again quickly.
    pub fn clear(&mut self) {
        self.cancel_pending();
        self.cache.clear();
        self.pinned.fill(None);
        self.cache_entries = 0;
        self.cache_bytes = 0;
    }

    pub fn needs_redraw(&self, loaded: &LoadedArtwork) -> bool {
        loaded.image.is_ok() && !matches!(self.pending.get(&loaded.request), Some(Pending::Nearby))
    }

    /// How long to wait for a cover on screen that is missing only because of a passing problem.
    pub fn retry_in(&self, loaded: &LoadedArtwork) -> Option<Duration> {
        let passing = loaded.image.as_ref().is_err_and(temporary_failure)
            && !matches!(self.pending.get(&loaded.request), Some(Pending::Nearby));
        passing.then(|| self.retry_delay(&loaded.request))
    }

    fn retry_delay(&self, request: &ArtworkRequest) -> Duration {
        match self
            .cache
            .get(&request.url)
            .and_then(|sizes| sizes.get(&request.resolution))
        {
            Some(CachedArtwork::Failed { delay, .. }) => (*delay * 2).min(LONGEST_RETRY_DELAY),
            _ => RETRY_DELAY,
        }
    }

    /// Lets covers that failed be tried again at once, now that the connection is back.
    pub fn forget_failures(&mut self) {
        self.cache.retain(|_, sizes| {
            sizes.retain(|_, cached| matches!(cached, CachedArtwork::Loaded { .. }));
            !sizes.is_empty()
        });
        self.cache_entries = self.cache.values().map(HashMap::len).sum();
    }

    pub fn insert(&mut self, loaded: LoadedArtwork) -> Vec<Arc<RenderImage>> {
        let mut evicted = Vec::new();
        let pending = self.pending.remove(&loaded.request);
        let bytes = loaded.image.as_ref().map_or(0, |image| {
            (0..image.frame_count())
                .filter_map(|frame| image.as_bytes(frame))
                .map(<[u8]>::len)
                .sum()
        });
        self.next_use += 1;
        let last_used = self.next_use;
        let delay = self.retry_delay(&loaded.request);
        let previous = self.cache.entry(loaded.request.url).or_default().insert(
            loaded.request.resolution,
            match loaded.image {
                Ok(image) => {
                    self.cache_bytes += bytes;
                    CachedArtwork::Loaded {
                        image,
                        bytes,
                        last_used,
                    }
                }
                Err(_) => CachedArtwork::Failed {
                    delay,
                    // Repaints must not repeat a failed download of a nearby cover, but
                    // the cover gets another try as soon as it is in view.
                    retry_at: if pending == Some(Pending::Nearby) {
                        Instant::now()
                    } else {
                        Instant::now() + delay
                    },
                    last_used,
                },
            },
        );
        match previous {
            Some(CachedArtwork::Loaded { image, bytes, .. }) => {
                self.cache_bytes -= bytes;
                evicted.push(image);
            }
            Some(CachedArtwork::Failed { .. }) => {}
            None => self.cache_entries += 1,
        }
        let budget = cache_budget(self.scale);
        while self.cache_entries > CACHE_ENTRIES || self.cache_bytes > budget {
            let Some((oldest_url, oldest_resolution)) = self
                .cache
                .iter()
                .flat_map(|(url, sizes)| {
                    sizes
                        .iter()
                        .map(move |(&resolution, cached)| (url, resolution, cached))
                })
                .min_by_key(|(_, _, cached)| {
                    let pinned = matches!(cached, CachedArtwork::Loaded { image, .. }
                        if self.pinned.contains(&Some(image.id)));
                    (pinned, cached.last_used())
                })
                .map(|(url, resolution, _)| (url.clone(), resolution))
            else {
                break;
            };
            if let Some(CachedArtwork::Loaded { image, bytes, .. }) =
                self.remove_cached(&oldest_url, oldest_resolution)
            {
                self.cache_bytes -= bytes;
                evicted.push(image);
            }
        }
        evicted
    }

    fn remove_cached(&mut self, url: &str, resolution: Resolution) -> Option<CachedArtwork> {
        let sizes = self.cache.get_mut(url)?;
        let removed = sizes.remove(&resolution);
        if removed.is_some() {
            self.cache_entries -= 1;
        }
        if sizes.is_empty() {
            self.cache.remove(url);
        }
        removed
    }
}

fn load<'c>(
    client: impl Fn() -> Option<&'c reqwest::blocking::Client> + Copy,
    request: &ArtworkRequest,
    disk: &DiskCache,
) -> anyhow::Result<RenderImage> {
    let urls = sources(&request.url, request.resolution);
    let sources = urls
        .iter()
        .filter_map(|url| artwork_url(url).ok().map(|parsed| (url.as_str(), parsed)));
    load_sources(client, request.resolution, disk, sources)
}

fn load_sources<'a, 'c>(
    client: impl Fn() -> Option<&'c reqwest::blocking::Client> + Copy,
    resolution: Resolution,
    disk: &DiskCache,
    sources: impl IntoIterator<Item = (&'a str, reqwest::Url)>,
) -> anyhow::Result<RenderImage> {
    let (width, height) = resolution.box_size();
    let fits = |image: &RenderImage| {
        let size = image.size(0);
        size.width.0 >= width as i32 && size.height.0 >= height as i32
    };
    let mut missing = Vec::new();
    let mut fallback = None;
    for (url, parsed) in sources {
        let key = artwork_key(url);
        let still = parsed.host_str() == Some("i.ytimg.com")
            && !matches!(resolution, Resolution::Comment { .. });
        if let Some(image) = cached_image(disk, &key, resolution, still) {
            if missing.is_empty() || fits(&image) {
                return Ok(image);
            }
            // This copy needs stretching. Try the larger sizes before using it.
            fallback = Some(image);
            break;
        }
        // A smaller window can reuse a still saved at a larger size.
        // Keep a cold request small even if those files are missing.
        if still
            && !resolution.needs_larger_still()
            && let Some([hd, sd]) = larger_stills(&parsed)
        {
            for other in [sd, hd] {
                if other != url
                    && let Some(image) = cached_image(disk, &artwork_key(&other), resolution, true)
                    && fits(&image)
                {
                    return Ok(image);
                }
            }
        }
        missing.push(ArtworkSource {
            url: parsed,
            key,
            still,
        });
    }

    let mut replay = None;
    let mut failure = anyhow::anyhow!("Artwork has no source");
    for source in missing {
        match source.fetch(client, resolution, disk, None) {
            Ok(image) => return Ok(image),
            Err(error) if replay.is_none() && temporary_failure(&error) => replay = Some(source),
            Err(error) => failure = error,
        }
    }
    if let Some(image) = fallback {
        return Ok(image);
    }
    match replay {
        Some(source) => source.fetch(client, resolution, disk, Some(REPLAY_TIMEOUT)),
        None => Err(failure),
    }
}

/// The URLs to try for `url` at `resolution`, best first. Google's image
/// service sizes art on request, as the web's `=w544-h544-l90-rj` URLs do.
/// Video stills come in fixed sizes, and the HD ones may not exist, so a
/// frame larger than the listed still tries them before the listed one.
fn sources(url: &str, resolution: Resolution) -> Vec<String> {
    if matches!(resolution, Resolution::Comment { .. }) {
        return vec![url.to_owned()];
    }
    let (width, height) = resolution.box_size();
    if let (listed, Some(larger)) = larger_cover(url) {
        return if width.max(height) > LISTED_COVER_WIDTH {
            vec![larger.to_owned(), listed.to_owned()]
        } else {
            vec![listed.to_owned()]
        };
    }
    if let Some(sized) = google_sized(url, width, height) {
        return vec![sized];
    }
    if resolution.needs_larger_still()
        && let Ok(parsed) = reqwest::Url::parse(url)
        && let Some([hd, sd]) = larger_stills(&parsed)
    {
        let mut urls = vec![hd, sd, url.to_owned()];
        urls.dedup();
        return urls;
    }
    vec![url.to_owned()]
}

fn larger_stills(url: &reqwest::Url) -> Option<[String; 2]> {
    if url.host_str() != Some("i.ytimg.com") {
        return None;
    }
    let mut path = url.path_segments()?;
    let ("vi", id, file, None) = (path.next()?, path.next()?, path.next()?, path.next()) else {
        return None;
    };
    matches!(
        file.split('.').next()?,
        "default" | "mqdefault" | "hqdefault" | "sddefault" | "hq720"
    )
    .then(|| {
        [
            format!("https://i.ytimg.com/vi/{id}/maxresdefault.jpg"),
            format!("https://i.ytimg.com/vi/{id}/sddefault.jpg"),
        ]
    })
}

/// Rewrites a Google image URL's size options (`w`, `h` or `s`) to cover a
/// box of `width` by `height` pixels at the URL's own aspect ratio, keeping
/// its crop and quality options.
fn google_sized(url: &str, width: u32, height: u32) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    if !(host.ends_with(".googleusercontent.com") || host.ends_with(".ggpht.com"))
        || parsed.query().is_some()
    {
        return None;
    }
    let (base, options) = url.rsplit_once('=')?;
    fn size(option: &str) -> Option<(char, u32)> {
        let mut chars = option.chars();
        let kind = chars
            .next()
            .filter(|kind| matches!(kind, 'w' | 'h' | 's'))?;
        let size = chars.as_str().parse().ok().filter(|size| *size > 0)?;
        Some((kind, size))
    }
    let (mut source_width, mut source_height) = (None, None);
    for (kind, size) in options.split('-').filter_map(size) {
        match kind {
            'w' => source_width = Some(size),
            'h' => source_height = Some(size),
            _ => (source_width, source_height) = (Some(size), Some(size)),
        }
    }
    let aspect = source_width? as f32 / source_height? as f32;
    let target_width = width
        .max((height as f32 * aspect).ceil() as u32)
        .min((MAX_SIDE as f32 * aspect.min(1.)) as u32);
    let target_height = (target_width as f32 / aspect).round() as u32;
    if target_width == 0 || target_height == 0 {
        return None;
    }
    let options = options
        .split('-')
        .map(|option| match size(option) {
            Some(('w', _)) => format!("w{target_width}"),
            Some(('h', _)) => format!("h{target_height}"),
            Some(_) => format!("s{}", target_width.max(target_height)),
            None => option.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("-");
    Some(format!("{base}={options}"))
}

/// Parses `url` if it is served by one of YouTube's image hosts.
fn artwork_url(url: &str) -> anyhow::Result<reqwest::Url> {
    let parsed = reqwest::Url::parse(url)?;
    anyhow::ensure!(
        parsed.scheme() == "https"
            && parsed.host_str().is_some_and(|h| h == "i.ytimg.com"
                || h.ends_with(".googleusercontent.com")
                || h.ends_with(".ggpht.com")
                // Library art such as Liked Music and Episodes for Later.
                || (h == "www.gstatic.com" && parsed.path().starts_with("/youtube/media/ytm/"))
                // Collages the service draws without cookies: a radio's, and
                // generated mix covers such as New releases' New Release Mix.
                || (h == "music.youtube.com"
                    && matches!(parsed.path(), "/image/radioart" | "/image/mixart"))
                // The faces beside Home's invitation to pick favorite artists.
                || (h == "www.youtube.com"
                    && parsed.path().starts_with("/img/music/tastebuilder/"))),
        "Unsupported artwork host"
    );
    Ok(parsed)
}

fn artwork_key(url: &str) -> String {
    format!("{:x}", Sha1::digest(url.as_bytes()))
}

fn cached_image(
    disk: &DiskCache,
    key: &str,
    resolution: Resolution,
    still: bool,
) -> Option<RenderImage> {
    let bytes = disk.read(key)?;
    match decode(&bytes, resolution, still) {
        Ok(image) => Some(image),
        Err(_) => {
            disk.remove(key);
            None
        }
    }
}

struct ArtworkSource {
    url: reqwest::Url,
    key: String,
    still: bool,
}

impl ArtworkSource {
    fn fetch<'c>(
        &self,
        client: impl Fn() -> Option<&'c reqwest::blocking::Client>,
        resolution: Resolution,
        disk: &DiskCache,
        timeout: Option<Duration>,
    ) -> anyhow::Result<RenderImage> {
        let client = client().ok_or_else(|| anyhow::anyhow!("Artwork HTTP client unavailable"))?;
        let request = client.get(self.url.clone());
        let request = match timeout {
            Some(timeout) => request.timeout(timeout),
            None => request,
        };
        let bytes = download(request)?;
        let image = decode(&bytes, resolution, self.still)?;
        disk.write(&self.key, &bytes);
        Ok(image)
    }
}

fn download(request: reqwest::blocking::RequestBuilder) -> anyhow::Result<Vec<u8>> {
    // After sleep or a network change, the shared connection can be silently dead.
    static COVERS: Replies = Replies::new(Duration::from_millis(1000));
    let mut bytes = Vec::new();
    send_read(request, &COVERS)?
        .error_for_status()?
        .take(DOWNLOAD_BYTES + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= DOWNLOAD_BYTES,
        "Artwork response is too large"
    );
    Ok(bytes)
}

/// The encoded art at `url`, sized to cover a `side` pixel square, for system
/// surfaces that decode it themselves.
#[cfg(any(target_os = "macos", windows))]
pub(crate) fn download_square(url: &str, side: u32) -> anyhow::Result<Vec<u8>> {
    let client = CLIENT
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Artwork HTTP client unavailable"))?;
    let mut failure = anyhow::anyhow!("Artwork has no source");
    for source in sources(
        url,
        Resolution::Cover {
            width: side,
            height: side,
        },
    ) {
        match artwork_url(&source).and_then(|url| download(client.get(url).timeout(SQUARE_TIMEOUT)))
        {
            Ok(bytes) => return Ok(bytes),
            Err(error) => failure = error,
        }
    }
    Err(failure)
}

fn is_valid_disk_key(key: &str) -> bool {
    key.len() == 40 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn open_regular_file(path: &Path) -> Option<(File, fs::Metadata)> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .ok()?
    };
    #[cfg(not(unix))]
    let file = {
        if !fs::symlink_metadata(path).ok()?.is_file() {
            return None;
        }
        File::open(path).ok()?
    };
    let metadata = file.metadata().ok()?;
    metadata.is_file().then_some((file, metadata))
}

fn read_bounded_file(file: &File, expected_bytes: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(
        (expected_bytes as usize)
            .saturating_add(1)
            .min(DOWNLOAD_BYTES as usize + 1),
    );
    file.take(DOWNLOAD_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= DOWNLOAD_BYTES).then_some(bytes)
}

fn refresh_file_mtime(path: &Path, file: &File, used: SystemTime) {
    // Persist LRU recency across launches without rewriting encoded image bytes.
    // Windows requires write access to update file timestamps.
    #[cfg(windows)]
    {
        let _ = file;
        let _ = File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(used));
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        let _ = file.set_modified(used);
    }
}

struct DiskEntry {
    bytes: u64,
    used: SystemTime,
}

struct DiskIndex {
    entries: HashMap<String, DiskEntry>,
    /// Keys deleted before the initial background directory scan completed,
    /// so the scan merge does not re-introduce them.
    removed: HashSet<String>,
    bytes: u64,
    scanned: bool,
}

impl DiskIndex {
    fn remove(&mut self, directory: &Path, key: &str) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes -= entry.bytes;
        } else if self.scanned {
            return;
        }
        self.unlink(directory, key);
    }

    fn unlink(&mut self, directory: &Path, key: &str) {
        if !self.scanned {
            self.removed.insert(key.to_owned());
        }
        let _ = fs::remove_file(directory.join(key));
    }

    fn take_evicted(&mut self, high_water: u64, low_water: u64) -> Vec<String> {
        if self.bytes <= high_water {
            return Vec::new();
        }
        let target = low_water.min(high_water);
        let mut oldest = self
            .entries
            .iter()
            .map(|(key, entry)| (entry.used, entry.bytes, key.as_str()))
            .collect::<Vec<_>>();
        oldest.sort_unstable_by_key(|(used, _, _)| *used);
        let mut remaining = self.bytes;
        let mut evicted = Vec::new();
        for (used, bytes, key) in oldest {
            if remaining <= target && used.elapsed().unwrap_or_default() <= DISK_MAX_AGE {
                break;
            }
            remaining = remaining.saturating_sub(bytes);
            evicted.push(key.to_owned());
        }
        for key in &evicted {
            if let Some(entry) = self.entries.remove(key) {
                self.bytes -= entry.bytes;
            }
        }
        evicted
    }
}

enum DiskReadPlan {
    Indexed {
        expected_bytes: u64,
        refresh_mtime: Option<SystemTime>,
    },
    Direct,
    Miss,
}

struct DiskCache {
    directory: Option<PathBuf>,
    index: Arc<Mutex<DiskIndex>>,
    #[cfg(test)]
    scan: Mutex<Option<thread::JoinHandle<()>>>,
}

impl DiskCache {
    fn new(directory: Option<PathBuf>) -> Self {
        let directory = directory.filter(|directory| fs::create_dir_all(directory).is_ok());
        let index = Arc::new(Mutex::new(DiskIndex {
            entries: HashMap::new(),
            removed: HashSet::new(),
            bytes: 0,
            scanned: false,
        }));
        let scan = directory.clone().and_then(|directory| {
            let index = index.clone();
            thread::Builder::new()
                .name("artwork-disk-index".into())
                .spawn(move || Self::scan_directory(&directory, &index))
                .ok()
        });
        if scan.is_none() {
            index.lock().unwrap_or_else(PoisonError::into_inner).scanned = true;
        }
        Self {
            directory,
            index,
            #[cfg(test)]
            scan: Mutex::new(scan),
        }
    }

    fn scan_directory(directory: &Path, index: &Mutex<DiskIndex>) {
        let mut discovered = Vec::new();
        let mut expired = Vec::new();
        if let Ok(entries) = fs::read_dir(directory) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !is_valid_disk_key(&name) {
                    continue;
                }
                let Ok(metadata) = entry.metadata() else {
                    continue;
                };
                if !metadata.is_file() {
                    continue;
                }
                let used = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                if metadata.len() > DOWNLOAD_BYTES
                    || used.elapsed().unwrap_or_default() > DISK_MAX_AGE
                {
                    expired.push(name);
                    continue;
                }
                discovered.push((
                    name,
                    DiskEntry {
                        bytes: metadata.len(),
                        used,
                    },
                ));
            }
        }
        let evicted = {
            let mut guard = index.lock().unwrap_or_else(PoisonError::into_inner);
            for (name, entry) in discovered {
                if guard.removed.contains(&name) || guard.entries.contains_key(&name) {
                    continue;
                }
                guard.bytes += entry.bytes;
                guard.entries.insert(name, entry);
            }
            guard.removed.clear();
            guard.scanned = true;
            guard.take_evicted(DISK_BYTES, DISK_EVICT_TARGET_BYTES)
        };
        for key in expired.into_iter().chain(evicted) {
            Self::unlink_if_unused(directory, index, &key);
        }
    }

    // A worker can replace a cover between the scan and cleanup. Serialize each
    // unlink with the rename and index update in write, never the whole batch.
    fn unlink_if_unused(directory: &Path, index: &Mutex<DiskIndex>, key: &str) {
        let mut index = index.lock().unwrap_or_else(PoisonError::into_inner);
        if !index.entries.contains_key(key) {
            index.unlink(directory, key);
        }
    }

    #[cfg(test)]
    fn wait_for_index(&self) {
        if let Some(scan) = self.scan.lock().unwrap().take() {
            scan.join().unwrap();
        }
    }

    fn read(&self, key: &str) -> Option<Vec<u8>> {
        let directory = self.directory.as_ref()?;
        if !is_valid_disk_key(key) {
            return None;
        }
        let plan = {
            let mut index = self.index.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = index.entries.get_mut(key) {
                let elapsed = entry.used.elapsed().unwrap_or_default();
                if entry.bytes > DOWNLOAD_BYTES || elapsed > DISK_MAX_AGE {
                    index.remove(directory, key);
                    return None;
                }
                let now = SystemTime::now();
                entry.used = now;
                DiskReadPlan::Indexed {
                    expected_bytes: entry.bytes,
                    refresh_mtime: (elapsed >= DISK_MTIME_REFRESH).then_some(now),
                }
            } else if index.scanned || index.removed.contains(key) {
                DiskReadPlan::Miss
            } else {
                DiskReadPlan::Direct
            }
        };
        let path = directory.join(key);
        match plan {
            DiskReadPlan::Miss => None,
            DiskReadPlan::Indexed {
                expected_bytes,
                refresh_mtime,
            } => {
                let (file, _) = open_regular_file(&path)?;
                let bytes = read_bounded_file(&file, expected_bytes)?;
                if let Some(used) = refresh_mtime {
                    refresh_file_mtime(&path, &file, used);
                }
                Some(bytes)
            }
            DiskReadPlan::Direct => {
                let (file, metadata) = open_regular_file(&path)?;
                let file_bytes = metadata.len();
                let used = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                let elapsed = used.elapsed().unwrap_or_default();
                if file_bytes > DOWNLOAD_BYTES || elapsed > DISK_MAX_AGE {
                    Self::unlink_if_unused(directory, &self.index, key);
                    return None;
                }
                let bytes = read_bounded_file(&file, file_bytes)?;
                let now = SystemTime::now();
                if elapsed >= DISK_MTIME_REFRESH {
                    refresh_file_mtime(&path, &file, now);
                }
                let mut index = self.index.lock().unwrap_or_else(PoisonError::into_inner);
                if !index.scanned
                    && !index.removed.contains(key)
                    && !index.entries.contains_key(key)
                {
                    let len = bytes.len() as u64;
                    index.entries.insert(
                        key.to_owned(),
                        DiskEntry {
                            bytes: len,
                            used: now,
                        },
                    );
                    index.bytes += len;
                }
                Some(bytes)
            }
        }
    }

    fn write(&self, key: &str, bytes: &[u8]) {
        let Some(directory) = &self.directory else {
            return;
        };
        if !is_valid_disk_key(key) {
            return;
        }
        // tempfile passes both paths directly to Win32.
        #[cfg(windows)]
        let Ok(directory) = directory.canonicalize() else {
            return;
        };
        #[cfg(windows)]
        let directory = directory.as_path();
        let Ok(mut file) = tempfile::NamedTempFile::new_in(directory) else {
            return;
        };
        if file.write_all(bytes).is_err() {
            return;
        }
        let evicted = {
            let mut index = self.index.lock().unwrap_or_else(PoisonError::into_inner);
            if file.persist(directory.join(key)).is_err() {
                return;
            }
            index.removed.remove(key);
            if let Some(previous) = index.entries.insert(
                key.to_owned(),
                DiskEntry {
                    bytes: bytes.len() as u64,
                    used: SystemTime::now(),
                },
            ) {
                index.bytes -= previous.bytes;
            }
            index.bytes += bytes.len() as u64;
            index.take_evicted(DISK_BYTES, DISK_EVICT_TARGET_BYTES)
        };
        for evicted_key in evicted {
            Self::unlink_if_unused(directory, &self.index, &evicted_key);
        }
    }

    fn remove(&self, key: &str) {
        if !is_valid_disk_key(key) {
            return;
        }
        if let Some(directory) = &self.directory {
            self.index
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(directory, key);
        }
    }

    #[cfg(test)]
    fn evict_to(&self, high_water: u64, low_water: u64) {
        let evicted = self
            .index
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_evicted(high_water, low_water);
        if let Some(directory) = &self.directory {
            for evicted_key in evicted {
                Self::unlink_if_unused(directory, &self.index, &evicted_key);
            }
        }
    }
}

/// Decodes at the requested size, never enlarging. A 4:3 video still is a
/// 16:9 frame letterboxed in black, so it loses the bars as on the web.
fn decode(bytes: &[u8], resolution: Resolution, still: bool) -> anyhow::Result<RenderImage> {
    let source = std::io::Cursor::new(bytes);
    let mut reader = image::ImageReader::new(source.clone()).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(64 * 1024 * 1024);
    if matches!(
        resolution,
        Resolution::Comment {
            animation_bytes: 1..,
            ..
        }
    ) {
        match reader.format() {
            Some(image::ImageFormat::WebP) => {
                let mut decoder = image::codecs::webp::WebPDecoder::new(source)?;
                decoder.set_limits(limits.clone())?;
                if decoder.has_animation() {
                    return decode_animation(decoder.into_frames(), resolution);
                }
            }
            Some(image::ImageFormat::Gif) => {
                let mut decoder = image::codecs::gif::GifDecoder::new(source)?;
                decoder.set_limits(limits.clone())?;
                return decode_animation(decoder.into_frames(), resolution);
            }
            _ => {}
        }
    }
    reader.limits(limits);
    let mut image = reader.decode()?;
    if still && image.width() * 3 == image.height() * 4 {
        let height = image.width() * 9 / 16;
        image = image.crop_imm(0, (image.height() - height) / 2, image.width(), height);
    }
    Ok(RenderImage::new(vec![image::Frame::new(render_pixels(
        image, resolution,
    ))]))
}

fn decode_animation(
    frames: image::Frames<'_>,
    resolution: Resolution,
) -> anyhow::Result<RenderImage> {
    let shrink_frames = |frames: &mut [image::Frame], width, height| {
        let mut total = 0;
        for frame in frames {
            let pixels = image::imageops::thumbnail(frame.buffer(), width, height);
            total += pixels.as_raw().len();
            *frame = image::Frame::from_parts(pixels, 0, 0, frame.delay());
        }
        total
    };
    let mut target = resolution;
    let mut decoded: Vec<image::Frame> = Vec::new();
    let mut bytes = 0;
    for frame in frames {
        if decoded.len() >= ANIMATION_FRAMES {
            decoded.truncate(1);
            break;
        }
        let frame = frame?;
        let delay = frame.delay();
        let mut pixels = render_pixels(frame.into_buffer().into(), target);
        while bytes + pixels.as_raw().len() > ANIMATION_BYTES {
            let width = (pixels.width() / 2).max(1);
            let height = (pixels.height() / 2).max(1);
            target = Resolution::Cover { width, height };
            pixels = image::imageops::thumbnail(&pixels, width, height);
            bytes = shrink_frames(&mut decoded, width, height);
        }
        bytes += pixels.as_raw().len();
        decoded.push(image::Frame::from_parts(pixels, 0, 0, delay));
    }
    anyhow::ensure!(!decoded.is_empty(), "Comment animation has no frames");
    if let Resolution::Comment {
        animation_bytes, ..
    } = resolution
        && decoded.len() > 1
        && bytes > animation_bytes
    {
        // The frame count is known now. Fit the clip to its share without dropping frames.
        let scale = (animation_bytes as f64 / bytes as f64).sqrt();
        let shrink = |side| ((side as f64 * scale) as u32).max(1);
        let (width, height) = decoded[0].buffer().dimensions();
        shrink_frames(&mut decoded, shrink(width), shrink(height));
    }
    Ok(RenderImage::new(decoded))
}

fn render_pixels(image: image::DynamicImage, resolution: Resolution) -> image::RgbaImage {
    let mut pixels = match resolution {
        Resolution::Cover { width, height } | Resolution::Comment { width, height, .. } => {
            let scale =
                (width as f32 / image.width() as f32).max(height as f32 / image.height() as f32);
            if scale < 1. {
                image.thumbnail_exact(
                    ((image.width() as f32 * scale).round() as u32).max(1),
                    ((image.height() as f32 * scale).round() as u32).max(1),
                )
            } else {
                image
            }
        }
        Resolution::Wash => image.thumbnail(WASH, WASH),
    }
    .into_rgba8();
    if resolution == Resolution::Wash {
        // About the web's 80px blur once the wash is stretched across the page.
        pixels = image::imageops::blur(&pixels, 4.);
    }
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    pixels
}

/// Downscales (and blurs, for [`Resolution::Wash`]) an already-loaded BGRA cover
/// in memory so smaller thumbnails and washes reuse it without extra HTTP fetches.
/// Both `thumbnail` and Gaussian `blur` act independently per channel, so operating
/// directly on BGRA bytes preserves the exact channel order expected by GPUI.
fn derive_from_loaded(source: &RenderImage, resolution: Resolution) -> Option<RenderImage> {
    if source.frame_count() != 1 || matches!(resolution, Resolution::Comment { .. }) {
        return None;
    }
    let size = source.size(0);
    let src_w = u32::try_from(size.width.0).ok()?;
    let src_h = u32::try_from(size.height.0).ok()?;
    let (target_w, target_h) = resolution.box_size();
    if (target_w == 0 && target_h == 0) || src_w < target_w || src_h < target_h {
        return None;
    }
    let bytes = source.as_bytes(0)?;
    let bgra = image::RgbaImage::from_raw(src_w, src_h, bytes.to_vec())?;
    let pixels = match resolution {
        Resolution::Cover { width, height } => {
            let scale = (width as f32 / src_w as f32).max(height as f32 / src_h as f32);
            if scale < 1. {
                image::imageops::thumbnail(
                    &bgra,
                    ((src_w as f32 * scale).round() as u32).max(1),
                    ((src_h as f32 * scale).round() as u32).max(1),
                )
            } else {
                bgra
            }
        }
        Resolution::Wash => {
            let scale = (WASH as f32 / src_w as f32).min(WASH as f32 / src_h as f32);
            let small = if scale < 1. {
                image::imageops::thumbnail(
                    &bgra,
                    ((src_w as f32 * scale).round() as u32).max(1),
                    ((src_h as f32 * scale).round() as u32).max(1),
                )
            } else {
                bgra
            };
            image::imageops::blur(&small, 4.)
        }
        Resolution::Comment { .. } => return None,
    };
    Some(RenderImage::new(vec![image::Frame::new(pixels)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use gpui::{px, size};

    const ROW: Resolution = Resolution::Cover {
        width: 48,
        height: 48,
    };
    const HERO: Resolution = Resolution::Cover {
        width: 1536,
        height: 1536,
    };

    fn edge(pixels: f32) -> Size<Pixels> {
        size(px(pixels), px(pixels))
    }

    fn fixture() -> (Artwork, Arc<RequestQueue>) {
        let queue = Arc::new(RequestQueue::new());
        (
            Artwork {
                queue: queue.clone(),
                pool: None,
                pending: HashMap::new(),
                cache: HashMap::new(),
                pinned: [None; 2],
                cache_entries: 0,
                cache_bytes: 0,
                next_use: 0,
                scale: 1.,
            },
            queue,
        )
    }

    fn request(url: &str, resolution: Resolution) -> ArtworkRequest {
        ArtworkRequest {
            url: url.to_owned(),
            resolution,
        }
    }

    fn image(width: u32, height: u32) -> Arc<RenderImage> {
        Arc::new(RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::new(width, height),
        )]))
    }

    #[test]
    fn comment_images_keep_frame_colors_and_delays() {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            for (rgba, delay) in [([255, 0, 0, 255], 80), ([0, 0, 255, 255], 160)] {
                encoder
                    .encode_frame(image::Frame::from_parts(
                        image::RgbaImage::from_pixel(2, 2, image::Rgba(rgba)),
                        0,
                        0,
                        image::Delay::from_numer_denom_ms(delay, 1),
                    ))
                    .unwrap();
            }
        }
        let still = decode(&bytes, Resolution::comment(edge(2.), 1., 0), false).unwrap();
        assert_eq!(still.frame_count(), 1);
        let image = decode(&bytes, Resolution::comment(edge(2.), 1., 1), false).unwrap();
        assert_eq!(still.as_bytes(0), image.as_bytes(0));
        assert_eq!(image.frame_count(), 2);
        assert_eq!(&image.as_bytes(0).unwrap()[..4], [0, 0, 255, 255]);
        assert_eq!(&image.as_bytes(1).unwrap()[..4], [255, 0, 0, 255]);
        assert_eq!(Duration::from(image.delay(0)), Duration::from_millis(80));
        assert_eq!(Duration::from(image.delay(1)), Duration::from_millis(160));
    }

    #[test]
    fn three_large_comment_animations_stay_loaded_together() {
        let (mut artwork, queue) = fixture();
        let size = size(px(226.), px(128.));
        let clips = ["first", "second", "third"];
        let resolution = Resolution::comment(size, 1., clips.len());
        let frames = image::Frames::new(Box::new((0..135).map(|_| {
            Ok(image::Frame::from_parts(
                image::RgbaImage::new(226, 128),
                0,
                0,
                image::Delay::from_numer_denom_ms(90, 1),
            ))
        })));
        let image = Arc::new(decode_animation(frames, resolution).unwrap());
        assert_eq!(image.frame_count(), 135);
        assert_eq!(Duration::from(image.delay(134)), Duration::from_millis(90));
        for url in clips {
            artwork.insert(LoadedArtwork {
                request: request(url, resolution),
                image: Ok(image.clone()),
            });
        }
        for url in clips {
            assert!(artwork.get_comment_image(url, size, clips.len()).is_some());
        }
        assert!(queue.is_empty());
        // Expanding replies changes the allocation while this comment stays on screen.
        assert!(artwork.get_comment_image("first", size, 5).is_some());
    }

    #[test]
    fn long_comment_animations_keep_playing_at_a_smaller_decode_size() {
        let frames = image::Frames::new(Box::new(
            (0..207).map(|_| Ok(image::Frame::new(image::RgbaImage::new(226, 128)))),
        ));
        let image =
            decode_animation(frames, Resolution::comment(size(px(226.), px(128.)), 1., 1)).unwrap();
        assert_eq!(image.frame_count(), 207);
        assert_eq!(image.size(0).width.0, 113);
        assert_eq!(image.size(206), image.size(0));
    }

    #[test]
    fn disk_cache_survives_restart_evicts_oldest_and_recovers_corruption() {
        let directory = tempfile::tempdir().unwrap();
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let disk = DiskCache::new(Some(directory.path().to_owned()));
        disk.write(&a, b"first");
        disk.write(&b, b"second");
        drop(disk);
        let disk = DiskCache::new(Some(directory.path().to_owned()));
        disk.wait_for_index();
        assert_eq!(disk.read(&a).unwrap(), b"first");
        disk.evict_to(6, 6);
        assert!(disk.read(&a).is_some());
        assert!(disk.read(&b).is_none());
        assert!(disk.index.lock().unwrap().bytes <= 6);
        disk.index.lock().unwrap().entries.get_mut(&a).unwrap().used =
            SystemTime::now() - DISK_MAX_AGE - Duration::from_secs(1);
        assert!(disk.read(&a).is_none());
        assert!(!directory.path().join(a).exists());
    }

    #[cfg(windows)]
    #[test]
    fn persists_artwork_with_a_long_windows_path() {
        let profile = tempfile::tempdir().unwrap();
        let directory = profile
            .path()
            .join("Répertoire de musique ".repeat(7) + "data")
            .join("local application data ".repeat(7) + "artwork");
        let key = "a".repeat(40);
        DiskCache::new(Some(directory.clone())).write(&key, b"saved artwork");
        assert_eq!(
            DiskCache::new(Some(directory)).read(&key).unwrap(),
            b"saved artwork"
        );
    }

    #[test]
    #[ignore = "downloads three public thumbnails; warm restart has networking disabled"]
    fn live_artwork_warm_restart_avoids_downloads() {
        let directory = tempfile::tempdir().unwrap();
        let online = reqwest::blocking::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();
        let disk = DiskCache::new(Some(directory.path().to_owned()));
        let requests = ["default.jpg", "mqdefault.jpg", "hqdefault.jpg"]
            .map(|name| request(&format!("https://i.ytimg.com/vi/csILUDfmtqM/{name}"), ROW));
        for request in &requests {
            load(|| Some(&online), request, &disk).unwrap();
        }
        assert_eq!(disk.index.lock().unwrap().entries.len(), 3);
        drop(disk);
        let offline = reqwest::blocking::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap())
            .timeout(Duration::from_secs(1))
            .build()
            .unwrap();
        let disk = DiskCache::new(Some(directory.path().to_owned()));
        for request in &requests {
            load(|| Some(&offline), request, &disk).unwrap();
        }
        // A corrupt entry must be discarded, allowing a subsequent online retry.
        let key = format!("{:x}", Sha1::digest(requests[0].url.as_bytes()));
        fs::write(directory.path().join(&key), b"broken image").unwrap();
        assert!(load(|| Some(&offline), &requests[0], &disk).is_err());
        load(|| Some(&online), &requests[0], &disk).unwrap();
    }

    #[test]
    fn navigation_discards_queued_artwork_and_keeps_in_flight_downloads() {
        let (mut artwork, queued) = fixture();
        let mut in_flight = Vec::new();
        for index in 0..3 {
            artwork.get(&format!("in-flight-{index}"), edge(48.));
            in_flight.push(queued.try_pop().unwrap());
        }
        for index in 0..64 {
            artwork.get(&format!("old-page-{index}"), edge(48.));
        }
        artwork.get("new-page", edge(48.));
        assert_eq!(queued.len(), 64);
        assert!(artwork.pending.contains_key(&request("new-page", ROW)));
        assert!(!artwork.pending.contains_key(&request("old-page-0", ROW)));

        artwork.cancel_pending();
        assert!(queued.is_empty());
        assert_eq!(artwork.pending.len(), 3);
        artwork.get("new-page", edge(48.));
        assert_eq!(queued.try_pop().unwrap(), request("new-page", ROW));
        for request in &in_flight {
            artwork.get(&request.url, edge(48.));
        }
        assert!(
            queued.is_empty(),
            "in-flight downloads must not be duplicated"
        );

        artwork.insert(LoadedArtwork {
            request: in_flight[0].clone(),
            image: Err(anyhow::anyhow!("no cover")),
        });
        assert!(!artwork.pending.contains_key(&in_flight[0]));
        artwork.get("old-page-0", edge(48.));
        assert_eq!(queued.try_pop().unwrap().url, "old-page-0");
    }

    #[test]
    fn returning_to_pending_covers_puts_them_ahead_of_offscreen_rows() {
        let (mut artwork, queued) = fixture();
        for row in 0..48 {
            artwork.get(&format!("row-{row}"), edge(48.));
        }
        for row in 0..8 {
            artwork.get(&format!("row-{row}"), edge(48.));
        }
        for row in (0..8).rev() {
            assert_eq!(
                queued.try_pop().unwrap().url,
                format!("row-{row}"),
                "visible covers should load first"
            );
        }
        assert_eq!(queued.len(), 40, "each URL is fetched once");
    }

    #[test]
    fn request_queue_serves_newest_first_evicts_oldest_and_drops_cleanly() {
        let (mut artwork, queued) = fixture();
        for url in ["first", "second", "third"] {
            artwork.get(url, edge(48.));
        }
        assert_eq!(queued.try_pop().unwrap().url, "third");
        assert_eq!(queued.try_pop().unwrap().url, "second");
        assert_eq!(queued.try_pop().unwrap().url, "first");
        assert!(queued.is_empty());

        for index in 0..REQUEST_QUEUE_CAPACITY {
            artwork.get(&format!("row-{index}"), edge(48.));
        }
        artwork.get("visible-latest-a", edge(48.));
        artwork.get("visible-latest-b", edge(48.));
        assert_eq!(queued.len(), REQUEST_QUEUE_CAPACITY);
        assert!(!artwork.pending.contains_key(&request("row-0", ROW)));
        assert!(!artwork.pending.contains_key(&request("row-1", ROW)));
        assert!(artwork.pending.contains_key(&request("row-2", ROW)));
        assert_eq!(queued.try_pop().unwrap().url, "visible-latest-b");
        assert_eq!(queued.try_pop().unwrap().url, "visible-latest-a");
        assert_eq!(
            queued.try_pop().unwrap().url,
            format!("row-{}", REQUEST_QUEUE_CAPACITY - 1)
        );

        // An evicted oldest row can be requested again once it scrolls back into view.
        artwork.get("row-0", edge(48.));
        assert!(artwork.pending.contains_key(&request("row-0", ROW)));
        assert_eq!(queued.try_pop().unwrap().url, "row-0");

        // Closing the queue via Artwork::drop wakes waiting workers cleanly.
        artwork.cancel_pending();
        assert!(queued.is_empty());
        let idle = Arc::new(AtomicUsize::new(0));
        let waiters: Vec<_> = (0..4)
            .map(|_| {
                let queue = queued.clone();
                let idle = idle.clone();
                thread::spawn(move || queue.pop_blocking(&idle))
            })
            .collect();
        let deadline = Instant::now() + Duration::from_secs(2);
        while idle.load(Ordering::Acquire) < 4 {
            assert!(Instant::now() < deadline, "waiters did not enter idle wait");
            thread::sleep(Duration::from_millis(2));
        }
        drop(artwork);
        for waiter in waiters {
            assert!(waiter.join().unwrap().is_none());
        }
    }

    #[test]
    fn loaded_artwork_reports_wash_resolution() {
        let cover = LoadedArtwork {
            request: request("art", ROW),
            image: Ok(image(48, 48)),
        };
        let wash = LoadedArtwork {
            request: request("art", Resolution::Wash),
            image: Ok(image(64, 64)),
        };
        assert!(!cover.is_wash());
        assert!(wash.is_wash());
    }

    #[test]
    fn failed_artwork_retries_on_access_after_its_cooldown() {
        let (mut artwork, queued) = fixture();
        artwork.get("artwork", edge(48.));
        let request = queued.try_pop().unwrap();
        artwork.insert(LoadedArtwork {
            request: request.clone(),
            image: Err(anyhow::anyhow!("no cover")),
        });
        for _ in 0..100 {
            assert!(artwork.get("artwork", edge(48.)).is_none());
        }
        assert!(queued.is_empty());

        let CachedArtwork::Failed { retry_at, .. } = artwork
            .cache
            .get_mut(&request.url)
            .unwrap()
            .get_mut(&request.resolution)
            .unwrap()
        else {
            panic!("failed downloads must have a retry deadline");
        };
        *retry_at = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        artwork.get("artwork", edge(48.));
        artwork.get("artwork", edge(48.));
        assert_eq!(queued.try_pop().unwrap(), request);
        assert!(queued.is_empty(), "only one retry may be in flight");

        let image = image(1, 1);
        artwork.insert(LoadedArtwork {
            request,
            image: Ok(image.clone()),
        });
        assert!(Arc::ptr_eq(
            &artwork.get("artwork", edge(48.)).unwrap(),
            &image
        ));
        assert!(queued.is_empty());
    }

    #[test]
    fn thumbnail_and_hero_requests_are_deduplicated_at_their_own_resolution() {
        let (mut artwork, queued) = fixture();
        for _ in 0..10 {
            artwork.get("shared-url", edge(48.));
            artwork.get("shared-url", edge(1200.));
        }
        assert_eq!(artwork.pending.len(), 2);
        assert_eq!(queued.try_pop().unwrap(), request("shared-url", HERO));
        assert_eq!(queued.try_pop().unwrap(), request("shared-url", ROW));
        assert!(queued.is_empty());

        let thumbnail = image(320, 180);
        let hero = image(1600, 900);
        for (resolution, image) in [(ROW, thumbnail.clone()), (HERO, hero.clone())] {
            artwork.insert(LoadedArtwork {
                request: request("shared-url", resolution),
                image: Ok(image),
            });
        }
        assert!(artwork.pending.is_empty());
        assert!(Arc::ptr_eq(
            &artwork.get("shared-url", edge(48.)).unwrap(),
            &thumbnail
        ));
        assert!(Arc::ptr_eq(
            &artwork.get("shared-url", edge(1200.)).unwrap(),
            &hero
        ));
        assert_eq!(artwork.cache["shared-url"].len(), 2);
        assert!(queued.is_empty());
    }

    #[test]
    fn entry_eviction_returns_decoded_images_for_gpu_cleanup() {
        let (mut artwork, _) = fixture();
        let image = image(1, 1);
        artwork.insert(LoadedArtwork {
            request: request("loaded", ROW),
            image: Ok(image.clone()),
        });
        for index in 0..CACHE_ENTRIES - 1 {
            assert!(
                artwork
                    .insert(LoadedArtwork {
                        request: request(&format!("failed-{index}"), ROW),
                        image: Err(anyhow::anyhow!("no cover")),
                    })
                    .is_empty()
            );
        }
        let evicted = artwork.insert(LoadedArtwork {
            request: request("new", ROW),
            image: Err(anyhow::anyhow!("no cover")),
        });
        assert_eq!(evicted.len(), 1);
        assert!(Arc::ptr_eq(&evicted[0], &image));
        assert_eq!(artwork.cache.len(), CACHE_ENTRIES);
        assert_eq!(artwork.cache_bytes, 0);
    }

    #[test]
    fn scrolling_keeps_the_displayed_cover_and_releases_it_on_track_change() {
        let (mut artwork, _) = fixture();
        let first = image(48, 48);
        let avatar = image(48, 48);
        let add = |art: &mut Artwork, url: &str, image| {
            art.insert(LoadedArtwork {
                request: request(url, ROW),
                image: Ok(image),
            })
        };
        add(&mut artwork, "playing", first.clone());
        artwork.get_pinned(PinnedCover::Player, Some("playing"), edge(40.));
        add(&mut artwork, "account", avatar.clone());
        artwork.get_pinned(PinnedCover::Avatar, Some("account"), edge(40.));
        for index in 0..CACHE_ENTRIES {
            let dropped = add(&mut artwork, &index.to_string(), image(1, 1));
            assert!(!dropped.contains(&first), "evicted the player cover");
            assert!(!dropped.contains(&avatar), "evicted the account avatar");
        }
        assert_eq!(artwork.cache_entries, CACHE_ENTRIES);
        add(&mut artwork, "next", image(48, 48));
        artwork.get_pinned(PinnedCover::Player, Some("next"), edge(40.));
        let dropped = add(&mut artwork, "another row", image(1, 1));
        assert_eq!(dropped, [first]);
    }

    #[test]
    fn a_hidpi_home_keeps_all_of_its_artwork() {
        let (mut artwork, _) = fixture();
        artwork.set_scale(2.);
        // Home at 2560x1440 and 2x: its background and thirty 512px cards.
        let background = image(3640, 1152);
        let cards = (0..30).map(|_| image(512, 512)).collect::<Vec<_>>();
        let mut evicted = artwork.insert(LoadedArtwork {
            request: request("background", HERO),
            image: Ok(background.clone()),
        });
        for (index, card) in cards.iter().enumerate() {
            evicted.extend(artwork.insert(LoadedArtwork {
                request: request(&index.to_string(), ROW),
                image: Ok(card.clone()),
            }));
        }
        assert!(evicted.is_empty(), "art on screen must stay cached");
        assert!(artwork.get_resolution("background", HERO).is_some());
        assert!(artwork.get_resolution("0", ROW).is_some());
    }

    #[test]
    fn replacing_a_cached_result_releases_its_previous_image_and_byte_charge() {
        let (mut artwork, _) = fixture();
        let original = image(320, 320);
        let replacement = image(160, 160);
        assert!(
            artwork
                .insert(LoadedArtwork {
                    request: request("same", ROW),
                    image: Ok(original.clone()),
                })
                .is_empty()
        );
        let evicted = artwork.insert(LoadedArtwork {
            request: request("same", ROW),
            image: Ok(replacement.clone()),
        });
        assert_eq!(evicted.len(), 1);
        assert!(Arc::ptr_eq(&evicted[0], &original));
        assert_eq!(artwork.cache.len(), 1);
        assert_eq!(artwork.cache_entries, 1);
        assert_eq!(artwork.cache_bytes, 160 * 160 * 4);
        assert!(Arc::ptr_eq(
            &artwork.get("same", edge(48.)).unwrap(),
            &replacement
        ));
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(width, height, |_, y| {
            // A 4:3 still letterboxes its 16:9 frame in black.
            let bar = (height - width * 9 / 16) / 2;
            if y < bar || y >= height - bar {
                image::Rgba([0, 0, 0, 255])
            } else {
                image::Rgba([200, 100, 50, 255])
            }
        }))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
        bytes.into_inner()
    }

    fn load_from_local_server(
        request: &ArtworkRequest,
        responses: Vec<(&'static str, Vec<u8>)>,
    ) -> (anyhow::Result<RenderImage>, Vec<String>) {
        use std::{
            io::{BufRead, BufReader},
            net::{TcpListener, TcpStream},
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut responses = responses.into_iter();
            let mut paths = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut headers = BufReader::new(&stream).lines();
                let Some(first) = headers.next() else {
                    return paths;
                };
                paths.push(first.unwrap().split_whitespace().nth(1).unwrap().to_owned());
                for header in headers {
                    if header.unwrap().is_empty() {
                        break;
                    }
                }
                let (status, bytes) = responses.next().unwrap_or(("404 Not Found", Vec::new()));
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                )
                .unwrap();
                stream.write_all(&bytes).unwrap();
            }
        });
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let disk = DiskCache::new(None);
        let urls = sources(&request.url, request.resolution);
        // Serve the selected paths over loopback without changing the production allowlist.
        let local = reqwest::Url::parse(&format!("http://{address}")).unwrap();
        let sources = urls.iter().map(|url| {
            let parsed = artwork_url(url).unwrap();
            let mut target = local.join(parsed.path()).unwrap();
            target.set_query(parsed.query());
            (url.as_str(), target)
        });
        let image = load_sources(|| Some(&client), request.resolution, &disk, sources);
        drop(TcpStream::connect(address).unwrap());
        (image, server.join().unwrap())
    }

    #[test]
    fn pending_banner_load_recovers_from_a_transient_response() {
        let (mut artwork, queued) = fixture();
        let url = "https://lh3.googleusercontent.com/banner=w2048-h1152-l90-rj";
        assert!(artwork.get(url, size(px(2048.), px(1000.))).is_none());
        let request = queued.try_pop().unwrap();
        let (image, paths) = load_from_local_server(
            &request,
            vec![
                ("503 Service Unavailable", vec![]),
                ("200 OK", png(2048, 1152)),
            ],
        );
        assert_eq!(
            paths,
            ["/banner=w2048-h1152-l90-rj", "/banner=w2048-h1152-l90-rj"]
        );
        let image = image.unwrap();
        let size = image.size(0);
        assert_eq!((size.width.0, size.height.0), (2048, 1152));
        assert!(artwork.pending.contains_key(&request));
        artwork.insert(LoadedArtwork {
            request,
            image: Ok(Arc::new(image)),
        });
        assert!(artwork.pending.is_empty());
        assert!(queued.is_empty());
    }

    #[test]
    fn replay_follows_all_fallbacks_and_only_the_first_transient_failure() {
        let max = "/vi/test/maxresdefault.jpg";
        let sd = "/vi/test/sddefault.jpg";
        let ok = "200 OK";
        let retry = "503 Service Unavailable";
        let statuses = [ok, retry, "502 Bad Gateway", "404 Not Found"];
        let images = [png(16, 9), png(32, 18), png(48, 27), png(64, 36)];
        for paths in [
            &[max, sd][..],
            &[max, sd, "/vi/test/sddefault.jpg?sqp=a&rs=b"],
            &[max, sd, "/vi/test/hqdefault.jpg"],
            &[max],
        ] {
            let listed = format!("https://i.ytimg.com{}", paths.last().unwrap());
            let request = request(&listed, HERO);
            // Enumerate one response per distinct source, using one digit per URL.
            for mut case in 0..statuses.len().pow(paths.len() as u32) {
                let initial: Vec<_> = paths
                    .iter()
                    .map(|_| {
                        let status = statuses[case % statuses.len()];
                        case /= statuses.len();
                        status
                    })
                    .collect();
                let success = initial.iter().position(|&s| s == ok);
                let replay = initial
                    .iter()
                    .position(|s| s.starts_with('5'))
                    .filter(|_| success.is_none());
                let mut expected = paths[..success.map_or(paths.len(), |i| i + 1)].to_vec();
                expected.extend(replay.map(|i| paths[i]));
                let last_statuses = if replay.is_some() {
                    &[ok, retry][..]
                } else {
                    &[ok][..]
                };
                for &last in last_statuses {
                    let statuses = initial.iter().copied().chain(replay.map(|_| last));
                    let width = statuses
                        .clone()
                        .position(|s| s == ok)
                        .map(|i| 16 * (i as i32 + 1));
                    let responses = statuses.zip(images.iter().cloned()).collect();
                    let (image, attempts) = load_from_local_server(&request, responses);
                    assert_eq!(attempts, expected, "{listed}, {initial:?}, replay {last}");
                    assert_eq!(
                        image.ok().map(|image| image.size(0).width.0),
                        width,
                        "{listed}, {initial:?}, replay {last}"
                    );
                }
            }
        }
    }

    #[test]
    fn permanent_artwork_failures_are_attempted_once() {
        let request = request("https://lh3.googleusercontent.com/art", ROW);
        for response in [
            ("404 Not Found", vec![]),
            ("200 OK", b"not an image".to_vec()),
            ("200 OK", vec![0; DOWNLOAD_BYTES as usize + 1]),
        ] {
            let (image, paths) = load_from_local_server(&request, vec![response]);
            assert!(image.is_err());
            assert_eq!(paths, ["/art"]);
        }
    }

    #[test]
    fn decoding_covers_the_shown_size_without_enlarging_or_letterboxing() {
        let size = |bytes: Vec<u8>, resolution, still| {
            let image = decode(&bytes, resolution, still).unwrap();
            let size = image.size(0);
            (size.width.0, size.height.0)
        };
        // A square row covers its box with the frame's full height.
        assert_eq!(size(png(1920, 1080), ROW, false), (85, 48));
        assert_eq!(
            size(
                png(1920, 1080),
                Resolution::Cover {
                    width: 1536,
                    height: 0
                },
                false
            ),
            (1536, 864)
        );
        // Small art keeps its pixels; GPUI enlarges it as cheaply as the CPU.
        assert_eq!(size(png(120, 120), HERO, false), (120, 120));
        let image = decode(&png(480, 360), ROW, true).unwrap();
        let size = image.size(0);
        assert_eq!((size.width.0, size.height.0), (85, 48));
        let pixels = image.as_bytes(0).unwrap();
        assert!(
            pixels.chunks(4).all(|pixel| pixel[2] > 150),
            "a letterboxed still must lose its black bars"
        );
    }

    #[test]
    fn sources_ask_for_the_pixels_each_surface_shows() {
        let cover = |edge: f32, scale| Resolution::cover(size(px(edge), px(edge)), scale);
        assert_eq!(cover(48., 1.), ROW);
        assert_eq!(
            cover(48., 2.),
            Resolution::Cover {
                width: 96,
                height: 96
            }
        );
        assert_eq!(
            cover(5000., 1.),
            Resolution::Cover {
                width: 2048,
                height: 2048
            }
        );
        let album = "https://lh3.googleusercontent.com/album=w120-h120-l90-rj";
        assert_eq!(
            sources(album, cover(48., 2.)),
            ["https://lh3.googleusercontent.com/album=w96-h96-l90-rj"]
        );
        // A banner keeps its crop's aspect ratio at the shown width.
        assert_eq!(
            sources(
                "https://lh3.googleusercontent.com/banner=w1080-h450-p-l90-rj",
                Resolution::cover(size(px(1440.), px(400.)), 1.)
            ),
            ["https://lh3.googleusercontent.com/banner=w1536-h640-p-l90-rj"]
        );
        // On a dense display its height would ask for more than is decoded.
        assert_eq!(
            sources(
                "https://lh3.googleusercontent.com/banner=w1500-h625-p-l90-rj",
                Resolution::cover(size(px(1440.), px(660.)), 3.)
            ),
            ["https://lh3.googleusercontent.com/banner=w4096-h1707-p-l90-rj"]
        );
        assert_eq!(
            sources(
                "https://yt3.ggpht.com/avatar=s88-c-k-c0x00ffffff-no-rj",
                cover(36., 2.)
            ),
            ["https://yt3.ggpht.com/avatar=s96-c-k-c0x00ffffff-no-rj"]
        );
        let signed = "https://lh3.googleusercontent.com/art=w120-h120?sig=1";
        assert_eq!(sources(signed, HERO), [signed]);
        // Listed stills serve rows and cards; a larger frame tries the HD stills first.
        let still = "https://i.ytimg.com/vi/abcdefghijk/hqdefault.jpg?sqp=a&rs=b";
        assert_eq!(sources(still, cover(240., 1.)), [still]);
        assert_eq!(
            sources(still, cover(400., 1.)),
            [
                "https://i.ytimg.com/vi/abcdefghijk/maxresdefault.jpg",
                "https://i.ytimg.com/vi/abcdefghijk/sddefault.jpg",
                still
            ]
        );
        let library = "https://www.gstatic.com/youtube/media/ytm/images/pbg/liked-music.png";
        assert_eq!(sources(library, HERO), [library]);
        // A podcast's cover is listed in two fixed sizes: a card needs the larger on a dense display.
        let copy = |width: u32| {
            format!("https://i.ytimg.com/pl_c/PLa/studio_square_thumbnail.jpg?sqp={width}&rs=b")
        };
        let podcast = crate::catalog::thumbnail(&serde_json::json!({"thumbnails": [
            {"url": copy(120), "width": 120}, {"url": copy(226), "width": 226},
            {"url": copy(544), "width": 544}
        ]}))
        .unwrap();
        assert_eq!(sources(&podcast, cover(180., 1.)), [copy(226)]);
        assert_eq!(sources(&podcast, cover(180., 2.)), [copy(544), copy(226)]);
    }

    #[test]
    fn youtube_serves_only_generated_covers_and_the_artist_invitation() {
        for allowed in [
            "https://www.youtube.com/img/music/tastebuilder/shelf_thumbnail/v6/US_992_X_304.png",
            "https://music.youtube.com/image/mixart?r=EMgBGMgB",
            "https://music.youtube.com/image/radioart?r=EMgBGMgB",
        ] {
            assert!(artwork_url(allowed).is_ok(), "{allowed}");
        }
        for refused in [
            "https://www.youtube.com/watch?v=abcdefghijk",
            "https://www.youtube.com/img/music/tastebuilder/../../../watch",
            "https://music.youtube.com/youtubei/v1/browse",
            "https://music.youtube.com/image/mixart/../../watch",
            "http://music.youtube.com/image/mixart?r=EMgBGMgB",
        ] {
            assert!(artwork_url(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn stand_ins_match_the_largest_usable_decoded_cover() {
        // Different sources for one video can have different aspect ratios.
        let candidates = [(ROW, image(240, 48)), (HERO, image(128, 128))];
        for mask in 0..4 {
            let (mut artwork, _) = fixture();
            for (i, (resolution, image)) in candidates.iter().enumerate() {
                artwork.insert(LoadedArtwork {
                    request: request("art", *resolution),
                    image: (mask & (1 << i) != 0)
                        .then(|| image.clone())
                        .context("no cover"),
                });
            }
            for (url, resolution, side) in [("art", Resolution::Wash, 64), ("other", HERO, 256)] {
                artwork.insert(LoadedArtwork {
                    request: request(url, resolution),
                    image: Ok(image(side, side)),
                });
            }
            for scale in [1., 1.5, 2.] {
                artwork.set_scale(scale);
                for (w, h) in [
                    (0., 0.),
                    (300., 0.),
                    (0., 150.),
                    (150., 150.),
                    (192., 100.),
                    (193., 100.),
                ] {
                    // None of these boxes maps to ROW or HERO. A square is
                    // larger by area, while the wide still can cover more width.
                    let fits = |width: f32, height: f32| {
                        (w * scale / width).max(h * scale / height) <= 1.5
                    };
                    let expected = if mask & 2 != 0 && fits(128., 128.) {
                        Some(&candidates[1].1)
                    } else if mask & 1 != 0 && fits(240., 48.) {
                        Some(&candidates[0].1)
                    } else {
                        None
                    };
                    let got = artwork.get("art", size(px(w), px(h)));
                    assert_eq!(
                        got.as_ref().map(Arc::as_ptr),
                        expected.map(Arc::as_ptr),
                        "mask {mask}, {w}x{h} at {scale}x"
                    );
                }
            }
        }
    }

    #[test]
    fn pressure_retains_the_newest_suffix_that_fits_and_displays_its_largest_cover() {
        let sides = [32, 128, 512];
        let covers = sides.map(|side| image(side, side));
        // Two width-constrained images leave 80 KiB for older entries.
        let images = [Some(image(2048, 2555)), Some(image(2048, 2555))];
        let failures = vec![None; CACHE_ENTRIES - 2];
        for order in [
            [2, 1, 0],
            [2, 0, 1],
            [1, 2, 0],
            [1, 0, 2],
            [0, 1, 2],
            [0, 2, 1],
        ] {
            for (fillers, filler_bytes) in [
                (images.as_slice(), 2 * 2048 * 2555 * 4),
                (failures.as_slice(), 0),
            ] {
                let (mut artwork, queued) = fixture();
                for (i, &side) in sides.iter().enumerate().rev() {
                    let resolution = Resolution::Cover {
                        width: side,
                        height: side,
                    };
                    artwork.insert(LoadedArtwork {
                        request: request("art", resolution),
                        image: Ok(covers[i].clone()),
                    });
                }
                for i in order {
                    artwork.get("art", edge(sides[i] as f32));
                }
                let mut evicted = Vec::new();
                let resolution = Resolution::Cover {
                    width: 2048,
                    height: 0,
                };
                for (i, image) in fillers.iter().enumerate() {
                    evicted.extend(artwork.insert(LoadedArtwork {
                        request: request(&format!("filler-{i}"), resolution),
                        image: image.clone().context("no cover"),
                    }));
                }
                let bytes = |indices: &[usize]| {
                    indices
                        .iter()
                        .map(|&i| (sides[i] as usize).pow(2) * 4)
                        .sum::<usize>()
                        + filler_bytes
                };
                let kept = (0..=3)
                    .map(|n| &order[n..])
                    .find(|suffix| {
                        suffix.len() + fillers.len() <= CACHE_ENTRIES
                            && bytes(suffix) <= CACHE_BYTES
                    })
                    .unwrap();
                assert_eq!(artwork.cache_bytes, bytes(kept));
                assert_eq!(artwork.cache_entries, kept.len() + fillers.len());
                let released = &order[..3 - kept.len()];
                assert_eq!(evicted.len(), released.len());
                for (got, &i) in evicted.iter().zip(released) {
                    assert!(Arc::ptr_eq(got, &covers[i]));
                }
                let expected = kept.iter().copied().filter(|&i| sides[i] >= 100).max();
                for _ in 0..2 {
                    let got = artwork.get("art", edge(150.));
                    assert_eq!(
                        got.as_ref().map(Arc::as_ptr),
                        expected.map(|i| Arc::as_ptr(&covers[i])),
                        "order {order:?}, {} pressure entries",
                        fillers.len()
                    );
                }
                assert_eq!(queued.len(), 1);
            }
        }
    }

    #[test]
    fn smaller_covers_and_wash_derive_from_loaded_larger_cover_without_network() {
        let (mut artwork, queued) = fixture();
        // Seed a 512x512 BGRA cover (solid red in BGRA = [0, 0, 255, 255]).
        let source = Arc::new(RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::from_pixel(512, 512, image::Rgba([0, 0, 255, 255])),
        )]));
        let large = Resolution::Cover {
            width: 512,
            height: 512,
        };
        artwork.insert(LoadedArtwork {
            request: request("cover-url", large),
            image: Ok(source.clone()),
        });

        // Requesting a 48px thumbnail attaches the loaded 512px cover as its mip source.
        assert!(artwork.get("cover-url", edge(48.)).is_some());
        let thumb_job = queued.try_pop_queued().unwrap();
        assert_eq!(thumb_job.request, request("cover-url", ROW));
        assert!(Arc::ptr_eq(thumb_job.source.as_ref().unwrap(), &source));
        let thumb = derive_from_loaded(thumb_job.source.as_deref().unwrap(), ROW).unwrap();
        assert_eq!((thumb.size(0).width.0, thumb.size(0).height.0), (48, 48));
        assert_eq!(&thumb.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);

        // Requesting the blurred wash also derives in memory from the loaded cover.
        assert!(artwork.get_wash("cover-url").is_none());
        let wash_job = queued.try_pop_queued().unwrap();
        assert_eq!(wash_job.request, request("cover-url", Resolution::Wash));
        assert!(Arc::ptr_eq(wash_job.source.as_ref().unwrap(), &source));
        let wash =
            derive_from_loaded(wash_job.source.as_deref().unwrap(), Resolution::Wash).unwrap();
        assert_eq!((wash.size(0).width.0, wash.size(0).height.0), (64, 64));
        assert_eq!(&wash.as_bytes(0).unwrap()[..4], &[0, 0, 255, 255]);

        // Requesting a larger 1536px cover cannot derive from 512px and stays None.
        artwork.get("cover-url", edge(1200.));
        let hero_job = queued.try_pop_queued().unwrap();
        assert_eq!(hero_job.request, request("cover-url", HERO));
        assert!(hero_job.source.is_none());

        // A cached Wash is never reused as a sharp Cover source.
        let (mut wash_only, wash_queue) = fixture();
        wash_only.insert(LoadedArtwork {
            request: request("wash-only", Resolution::Wash),
            image: Ok(Arc::new(wash)),
        });
        wash_only.get("wash-only", edge(48.));
        let row_from_wash = wash_queue.try_pop_queued().unwrap();
        assert!(row_from_wash.source.is_none());
    }

    #[test]
    fn a_much_smaller_size_never_stands_in_blurred() {
        let (mut artwork, queued) = fixture();
        artwork.get("art", edge(48.));
        let row = image(48, 48);
        artwork.insert(LoadedArtwork {
            request: queued.try_pop().unwrap(),
            image: Ok(row.clone()),
        });
        assert!(
            artwork.get("art", edge(1200.)).is_none(),
            "a row thumbnail stretched over the player page is a blur"
        );
        let hero = queued.try_pop().unwrap();
        assert_eq!(hero, request("art", HERO));
        let large = image(1536, 1536);
        artwork.insert(LoadedArtwork {
            request: hero,
            image: Ok(large.clone()),
        });
        assert!(Arc::ptr_eq(
            &artwork.get("art", edge(1200.)).unwrap(),
            &large
        ));
        assert!(Arc::ptr_eq(&artwork.get("art", edge(48.)).unwrap(), &row));
        assert!(
            artwork.get_wash("art").is_none(),
            "a wash is never the sharp art"
        );
    }

    #[test]
    fn a_resize_shows_the_largest_loaded_size_until_the_new_one_arrives() {
        let (mut artwork, queued) = fixture();
        let cover = image(768, 768);
        let row = image(48, 48);
        // The player page's cover loads, then the player bar's thumbnail.
        artwork.get("art", edge(700.));
        artwork.get("art", edge(40.));
        for image in [&row, &cover] {
            artwork.insert(LoadedArtwork {
                request: queued.try_pop().unwrap(),
                image: Ok(image.clone()),
            });
        }
        // A wider window asks for the next step; the cover stands in sharp.
        assert!(Arc::ptr_eq(
            &artwork.get("art", edge(1000.)).unwrap(),
            &cover
        ));
        assert_eq!(
            queued.try_pop().unwrap(),
            request(
                "art",
                Resolution::Cover {
                    width: 1024,
                    height: 1024
                }
            )
        );
    }

    #[test]
    fn disk_cache_throttles_mtime_updates_and_cleans_expired_on_startup() {
        let directory = tempfile::tempdir().unwrap();
        let fresh = "a".repeat(40);
        let stale = "b".repeat(40);
        let expired = "c".repeat(40);
        let disk = DiskCache::new(Some(directory.path().to_owned()));
        disk.write(&fresh, b"fresh");
        disk.write(&stale, b"stale");
        disk.write(&expired, b"expired");

        let ten_minutes_ago = SystemTime::now() - Duration::from_secs(10 * 60);
        let two_hours_ago = SystemTime::now() - Duration::from_secs(2 * 60 * 60);
        let too_old = SystemTime::now() - DISK_MAX_AGE - Duration::from_secs(60);
        File::options()
            .write(true)
            .open(directory.path().join(&fresh))
            .unwrap()
            .set_modified(ten_minutes_ago)
            .unwrap();
        File::options()
            .write(true)
            .open(directory.path().join(&stale))
            .unwrap()
            .set_modified(two_hours_ago)
            .unwrap();
        File::options()
            .write(true)
            .open(directory.path().join(&expired))
            .unwrap()
            .set_modified(too_old)
            .unwrap();
        drop(disk);

        let disk = DiskCache::new(Some(directory.path().to_owned()));
        disk.wait_for_index();
        assert!(!directory.path().join(&expired).exists());
        assert_eq!(disk.index.lock().unwrap().entries.len(), 2);

        let fresh_mtime_before = fs::metadata(directory.path().join(&fresh))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(disk.read(&fresh).unwrap(), b"fresh");
        let fresh_mtime_after = fs::metadata(directory.path().join(&fresh))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(
            fresh_mtime_before, fresh_mtime_after,
            "reads within the mtime refresh interval must skip set_modified"
        );

        let stale_mtime_before = fs::metadata(directory.path().join(&stale))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(disk.read(&stale).unwrap(), b"stale");
        let stale_mtime_after = fs::metadata(directory.path().join(&stale))
            .unwrap()
            .modified()
            .unwrap();
        assert!(
            stale_mtime_after > stale_mtime_before,
            "reads past the mtime refresh interval must persist recency"
        );
    }

    #[test]
    fn cleanup_keeps_a_cover_replaced_after_it_was_selected_for_eviction() {
        let directory = tempfile::tempdir().unwrap();
        let disk = DiskCache::new(Some(directory.path().to_owned()));
        disk.wait_for_index();
        let key = "a".repeat(40);
        disk.write(&key, b"old");
        let evicted = disk.index.lock().unwrap().take_evicted(0, 0);
        assert_eq!(evicted.len(), 1);

        disk.write(&key, b"new cover");
        DiskCache::unlink_if_unused(directory.path(), &disk.index, &evicted[0]);
        assert_eq!(disk.read(&key).unwrap(), b"new cover");
    }

    #[test]
    fn disk_cache_handles_concurrent_worker_reads_and_writes() {
        let directory = tempfile::tempdir().unwrap();
        let disk = Arc::new(DiskCache::new(Some(directory.path().to_owned())));
        let keys: Vec<String> = (0..64).map(|i| format!("{i:040x}")).collect();
        for (i, key) in keys.iter().enumerate() {
            disk.write(key, format!("seed-{i}").as_bytes());
        }
        thread::scope(|s| {
            for t in 0..WORKERS {
                let disk = Arc::clone(&disk);
                let keys = &keys;
                s.spawn(move || {
                    for i in 0..32 {
                        let key = &keys[(t * 7 + i) % keys.len()];
                        let got = disk.read(key).unwrap();
                        assert!(got.starts_with(b"seed-") || got.starts_with(b"updated-"));
                    }
                    let new_key = format!("{:040x}", 1_000 + t);
                    let payload = format!("updated-{t}");
                    disk.write(&new_key, payload.as_bytes());
                    assert_eq!(disk.read(&new_key).unwrap(), payload.as_bytes());
                });
            }
        });
        disk.wait_for_index();
        assert_eq!(disk.index.lock().unwrap().entries.len(), 64 + WORKERS);
    }

    #[test]
    fn disk_cache_reads_directly_before_index_scan_finishes() {
        let directory = tempfile::tempdir().unwrap();
        let valid = "1".repeat(40);
        let stale = "2".repeat(40);
        let expired = "3".repeat(40);
        let untouched = "4".repeat(40);
        let removed_early = "5".repeat(40);
        let oversized = "6".repeat(40);
        fs::write(directory.path().join(&valid), b"direct-hit").unwrap();
        fs::write(directory.path().join(&stale), b"stale-hit").unwrap();
        fs::write(directory.path().join(&expired), b"too-old").unwrap();
        fs::write(directory.path().join(&untouched), b"scanned-later").unwrap();
        fs::write(directory.path().join(&removed_early), b"bad-data").unwrap();
        File::create(directory.path().join(&oversized))
            .unwrap()
            .set_len(DOWNLOAD_BYTES + 1)
            .unwrap();

        let two_hours_ago = SystemTime::now()
            .checked_sub(Duration::from_secs(2 * 60 * 60))
            .unwrap();
        let too_old = SystemTime::now()
            .checked_sub(DISK_MAX_AGE + Duration::from_secs(60))
            .unwrap();
        File::options()
            .write(true)
            .open(directory.path().join(&stale))
            .unwrap()
            .set_modified(two_hours_ago)
            .unwrap();
        File::options()
            .write(true)
            .open(directory.path().join(&expired))
            .unwrap()
            .set_modified(too_old)
            .unwrap();

        #[cfg(unix)]
        let symlink_key = {
            let key = "7".repeat(40);
            let outside = directory.path().join("outside-secret");
            fs::write(&outside, b"secret").unwrap();
            std::os::unix::fs::symlink(&outside, directory.path().join(&key)).unwrap();
            key
        };

        // Construct an unscanned cache to exercise O(1) direct reads while the
        // background directory scan has not completed yet.
        let disk = DiskCache {
            directory: Some(directory.path().to_owned()),
            index: Arc::new(Mutex::new(DiskIndex {
                entries: HashMap::new(),
                removed: HashSet::new(),
                bytes: 0,
                scanned: false,
            })),
            scan: Mutex::new(None),
        };

        assert_eq!(disk.read(&valid).unwrap(), b"direct-hit");
        assert!(disk.read("../outside").is_none());
        assert!(disk.read(&expired).is_none());
        assert!(!directory.path().join(&expired).exists());
        assert!(disk.read(&oversized).is_none());
        assert!(!directory.path().join(&oversized).exists());
        #[cfg(unix)]
        assert!(disk.read(&symlink_key).is_none());

        let stale_before = fs::metadata(directory.path().join(&stale))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(disk.read(&stale).unwrap(), b"stale-hit");
        let stale_after = fs::metadata(directory.path().join(&stale))
            .unwrap()
            .modified()
            .unwrap();
        assert!(stale_after > stale_before);

        disk.remove(&removed_early);
        assert!(!directory.path().join(&removed_early).exists());
        assert!(disk.read(&removed_early).is_none());

        // Finishing the scan merges untouched entries without re-adding removed
        // keys or double-counting entries already read directly.
        DiskCache::scan_directory(directory.path(), &disk.index);
        let index = disk.index.lock().unwrap();
        assert!(index.scanned);
        assert!(index.removed.is_empty());
        assert_eq!(index.entries.len(), 3);
        assert_eq!(
            index.bytes,
            (b"direct-hit".len() + b"stale-hit".len() + b"scanned-later".len()) as u64
        );
        drop(index);
        assert_eq!(disk.read(&untouched).unwrap(), b"scanned-later");
    }

    #[test]
    fn disk_cache_eviction_hysteresis_evicts_down_to_target_budget() {
        let directory = tempfile::tempdir().unwrap();
        let disk = DiskCache::new(Some(directory.path().to_owned()));
        disk.wait_for_index();

        let now = SystemTime::now();
        let keys: Vec<String> = (0..10).map(|i| format!("{i:040x}")).collect();
        for (i, key) in keys.iter().enumerate() {
            disk.write(key, &[i as u8; 10]);
            disk.index
                .lock()
                .unwrap()
                .entries
                .get_mut(key)
                .unwrap()
                .used = now
                .checked_sub(Duration::from_secs((10 - i) as u64 * 10))
                .unwrap();
        }
        assert_eq!(disk.index.lock().unwrap().bytes, 100);

        // Below high-water mark: no eviction occurs.
        disk.evict_to(100, 70);
        assert_eq!(disk.index.lock().unwrap().bytes, 100);
        assert_eq!(disk.index.lock().unwrap().entries.len(), 10);

        // Crossing high-water mark evicts oldest entries down to the low-water target.
        disk.evict_to(95, 70);
        assert_eq!(disk.index.lock().unwrap().bytes, 70);
        assert_eq!(disk.index.lock().unwrap().entries.len(), 7);
        for old in &keys[..3] {
            assert!(!directory.path().join(old).exists());
        }
        for kept in &keys[3..] {
            assert!(directory.path().join(kept).exists());
        }

        // Additional writes within hysteresis headroom trigger no eviction until high_water.
        let extra = format!("{:040x}", 99);
        disk.write(&extra, &[0; 20]);
        assert_eq!(disk.index.lock().unwrap().bytes, 90);
        disk.evict_to(95, 70);
        assert_eq!(disk.index.lock().unwrap().bytes, 90);
    }

    #[test]
    fn cached_still_skips_larger_download_only_when_it_covers_the_frame() {
        let directory = tempfile::tempdir().unwrap();
        let disk = DiskCache::new(Some(directory.path().to_owned()));
        let sd = "https://i.ytimg.com/vi/test/sddefault.jpg";
        disk.write(&artwork_key(sd), &png(640, 480));
        let url = "https://i.ytimg.com/vi/test/hqdefault.jpg";
        let calls = std::cell::Cell::new(0);
        let offline = || {
            calls.set(calls.get() + 1);
            None
        };

        let card = Resolution::Cover {
            width: 512,
            height: 256,
        };
        let image = load(offline, &request(url, card), &disk).unwrap();
        assert_eq!(calls.get(), 0, "cached still covers this frame");
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (512, 288));

        // Retiling to a smaller window should reuse the same file.
        let small = Resolution::Cover {
            width: 256,
            height: 128,
        };
        let thumbnail = load(offline, &request(url, small), &disk);
        assert_eq!(calls.get(), 0, "smaller card should reuse the cached still");
        assert_eq!(thumbnail.unwrap().size(0).width.0, 256);

        // The black bars on the 4:3 file leave only 360 usable pixels.
        let taller = Resolution::Cover {
            width: 512,
            height: 384,
        };
        let fallback = load(offline, &request(url, taller), &disk).unwrap();
        assert_eq!(calls.get(), 1);
        assert_eq!(fallback.size(0).height.0, 360);
    }

    #[test]
    fn disk_cache_hit_skips_http_client_initialization() {
        let directory = tempfile::tempdir().unwrap();
        let disk = DiskCache::new(Some(directory.path().to_owned()));
        let url = "https://lh3.googleusercontent.com/cached=w48-h48-l90-rj";
        let key = format!("{:x}", Sha1::digest(url.as_bytes()));
        disk.write(&key, &png(48, 48));

        let client_calls = AtomicUsize::new(0);
        let image = load(
            || {
                client_calls.fetch_add(1, Ordering::SeqCst);
                None
            },
            &request(url, ROW),
            &disk,
        )
        .unwrap();
        assert_eq!(client_calls.load(Ordering::SeqCst), 0);
        assert_eq!(image.size(0).width.0, 48);
    }

    #[test]
    fn artwork_spawns_workers_lazily_on_demand() {
        let (mut artwork, _loaded) = Artwork::new();
        assert_eq!(artwork.pool.as_ref().unwrap().spawned, 0);

        artwork.get("https://invalid.example/not-allowlisted-1", edge(48.));
        assert_eq!(artwork.pool.as_ref().unwrap().spawned, 1);

        // Requesting many items in a burst scales up to at most WORKERS.
        for i in 0..WORKERS * 2 {
            artwork.get(
                &format!("https://invalid.example/not-allowlisted-{i}"),
                edge(48.),
            );
        }
        assert!(artwork.pool.as_ref().unwrap().spawned <= WORKERS);
    }

    fn artwork_with_idle_worker() -> Artwork {
        let (mut artwork, _loaded) = Artwork::new();
        let pool = artwork.pool.as_mut().unwrap();
        pool.spawned = 1;
        pool.idle.store(1, Ordering::Release);
        artwork.insert(LoadedArtwork {
            request: request("visible", ROW),
            image: Ok(image(48, 48)),
        });
        artwork
    }

    #[test]
    fn a_nearby_cover_that_scrolls_into_view_shows_from_the_download_in_flight() {
        let mut artwork = artwork_with_idle_worker();
        let load = |request| LoadedArtwork {
            request,
            image: Ok(image(48, 48)),
        };

        artwork.preload("below", edge(48.));
        let below = load(artwork.queue.try_pop().unwrap());
        assert!(!artwork.needs_redraw(&below));
        artwork.get("below", edge(48.));
        assert!(artwork.queue.is_empty(), "the row waits for that download");
        assert!(artwork.needs_redraw(&below));
        artwork.insert(below);
        assert!(artwork.get("below", edge(48.)).is_some());
    }

    #[test]
    fn a_nearby_cover_that_failed_is_tried_again_only_once_it_is_in_view() {
        let mut artwork = artwork_with_idle_worker();
        artwork.preload("below", edge(48.));
        let request = artwork.queue.try_pop().unwrap();
        artwork.insert(LoadedArtwork {
            request,
            image: Err(anyhow::anyhow!("no cover")),
        });

        artwork.preload("below", edge(48.));
        assert!(artwork.queue.is_empty());
        artwork.get("below", edge(48.));
        assert_eq!(artwork.queue.try_pop().unwrap().url, "below");
    }

    #[test]
    fn only_covers_that_could_load_later_are_retried_ever_less_often() {
        let mut artwork = artwork_with_idle_worker();
        let seconds = |seconds| Some(Duration::from_secs(seconds));
        for (status, waits) in [
            (
                "503 Service Unavailable",
                [30, 60, 120, 120].map(seconds).as_slice(),
            ),
            ("404 Not Found", &[None]),
        ] {
            for wait in waits {
                let request = request("https://lh3.googleusercontent.com/a=w48-h48", ROW);
                let replies = vec![(status, Vec::new()); 2];
                let (image, _) = load_from_local_server(&request, replies);
                let loaded = LoadedArtwork {
                    request,
                    image: image.map(Arc::new),
                };
                assert_eq!(artwork.retry_in(&loaded), *wait, "{status}");
                artwork.insert(loaded);
            }
        }
    }

    #[test]
    fn a_cover_an_outage_took_is_requested_as_soon_as_the_connection_returns() {
        let mut artwork = artwork_with_idle_worker();
        artwork.get("lost", edge(48.));
        let request = artwork.queue.try_pop().unwrap();
        artwork.insert(LoadedArtwork {
            request,
            image: Err(anyhow::anyhow!("offline")),
        });
        artwork.get("lost", edge(48.));
        assert!(artwork.queue.is_empty());

        artwork.forget_failures();
        artwork.get("lost", edge(48.));
        assert_eq!(artwork.queue.try_pop().unwrap().url, "lost");
        assert!(artwork.get("visible", edge(48.)).is_some());
    }

    #[test]
    fn nearby_covers_leave_workers_free_for_visible_ones() {
        let mut artwork = artwork_with_idle_worker();
        let pool = artwork.pool.as_mut().unwrap();
        pool.spawned = WORKERS;
        pool.idle.store(WORKERS, Ordering::Release);
        for cover in 0..WORKERS {
            artwork.preload(&format!("below-{cover}"), edge(48.));
        }
        let started = std::iter::from_fn(|| artwork.queue.try_pop()).count();
        assert!((1..WORKERS).contains(&started), "{started}");
    }

    #[test]
    fn nearby_covers_wait_until_no_visible_cover_needs_the_workers() {
        let mut artwork = artwork_with_idle_worker();
        artwork.get("visible-2", edge(48.));
        artwork.preload("below", edge(48.));
        assert_eq!(artwork.queue.try_pop().unwrap().url, "visible-2");
        assert!(artwork.queue.is_empty());
    }

    #[test]
    fn a_burst_of_covers_is_not_left_to_one_idle_worker() {
        let (mut artwork, _loaded) = Artwork::new();
        let pool = artwork.pool.as_mut().unwrap();
        pool.spawned = 1;
        pool.idle.store(1, Ordering::Release);

        artwork.get("https://invalid.example/first", edge(48.));
        assert_eq!(artwork.pool.as_ref().unwrap().spawned, 1);
        artwork.get("https://invalid.example/second", edge(48.));
        assert_eq!(artwork.pool.as_ref().unwrap().spawned, 2);
    }
}

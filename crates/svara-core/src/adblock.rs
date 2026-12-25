//! YouTube Music ad/tracker blocker with host/path rules, EasyList-style custom
//! rules, cosmetic filtering JS and a download-button injector script.

#[derive(Debug, Clone, PartialEq, Eq)]
enum CustomRule {
    HostSuffix(String),
    Substr(String),
}

#[derive(Debug, Clone)]
pub struct AdBlocker {
    block_host_suffixes: Vec<String>,
    block_substrings: Vec<String>,
    custom_block: Vec<CustomRule>,
    custom_allow: Vec<CustomRule>,
}

/// Hosts that serve ads/trackers and may never be unblocked by an allow rule.
const PURE_AD_HOST_SUFFIXES: &[&str] = &[
    "doubleclick.net",
    "googlesyndication.com",
    "googleadservices.com",
];

fn host_matches_suffix(host: &str, suffix: &str) -> bool {
    if host == suffix {
        return true;
    }
    if host.len() > suffix.len() && host.ends_with(suffix) {
        let boundary = host.len() - suffix.len() - 1;
        return host.as_bytes()[boundary] == b'.';
    }
    false
}

fn is_pure_ad_host(host: &str) -> bool {
    PURE_AD_HOST_SUFFIXES.iter().any(|s| host_matches_suffix(host, s))
}

fn looks_like_regex(rule: &str) -> bool {
    let body = rule.trim_start_matches("@@").trim_start_matches("||").trim_start_matches('|');
    if rule.trim_start_matches("@@").starts_with('/') && body.ends_with('/') && body.len() > 1 {
        return true;
    }
    if rule.trim_start_matches("@@").starts_with('/') && body.len() > 2 {
        // Plain path substrings like `/pagead/` start and end with '/' too; only treat as
        // regex when typical regex metacharacters are present.
        if body.contains('(') || body.contains('[') || body.contains("\\") || body.contains("*") || body.contains("+") {
            return true;
        }
        return false;
    }
    body.contains(".*") || body.contains("\\d") || body.contains("(") || body.contains("(?")
}

fn parse_single_rule(raw: &str) -> Option<CustomRule> {
    let mut s = raw.trim();
    if s.is_empty() || s.starts_with('!') || s.starts_with('#') || s.contains("##") || s.contains("#@#") {
        return None;
    }
    s = s.trim_start_matches("@@").trim();
    if let Some(dollar) = s.find('$') {
        s = &s[..dollar];
    }
    s = s.trim_end_matches('|').trim();
    if s.is_empty() || looks_like_regex(s) {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("||") {
        let rest = rest.trim_start_matches('|');
        let domain_end = rest.find(['^', '/', '?']).unwrap_or(rest.len());
        let domain = &rest[..domain_end];
        if !domain.is_empty() && domain.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_') {
            // Exact domain root rule `||domain.com^` (no path) -> host suffix rule.
            if rest[domain_end..].trim_matches('^').is_empty() {
                return Some(CustomRule::HostSuffix(domain.to_string()));
            }
        }
        // Pattern anchored to start of domain, e.g. `||example.com/ad` — strip `||` and trailing `^`
        // so substring matching against full lowercased URL works.
        let clean = lower.trim_start_matches("||").trim_start_matches('|').trim_end_matches('^');
        let clean = clean.trim_end_matches('|');
        return if clean.is_empty() { None } else { Some(CustomRule::Substr(clean.to_string())) };
    }
    let trimmed = lower.trim_start_matches('|').trim_end_matches('^').trim_end_matches('|');
    if trimmed.is_empty() {
        return None;
    }
    // Plain domain with no path separators -> host suffix.
    if !trimmed.contains('/') && !trimmed.contains('?') && !trimmed.contains(':') {
        let d = trimmed.trim_end_matches('^');
        if !d.is_empty() && d.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_') {
            return Some(CustomRule::HostSuffix(d.to_string()));
        }
    }
    Some(CustomRule::Substr(trimmed.to_string()))
}

fn rule_matches(rule: &CustomRule, host: &str, full_lower_url: &str) -> bool {
    match rule {
        CustomRule::HostSuffix(s) => host_matches_suffix(host, s),
        CustomRule::Substr(sub) => full_lower_url.contains(sub.as_str()),
    }
}

impl Default for AdBlocker {
    fn default() -> Self {
        Self::new()
    }
}

impl AdBlocker {
    pub fn new() -> Self {
        let block_host_suffixes = [
            "doubleclick.net",
            "googlesyndication.com",
            "googleadservices.com",
            "adservice.google.com",
            "googleads.g.doubleclick.net",
            "pubads.g.doubleclick.net",
            "securepubads.g.doubleclick.net",
            "pagead2.googlesyndication.com",
            "ade.googlesyndication.com",
            "ads.youtube.com",
            "stats.g.doubleclick.net",
            "ad.doubleclick.net",
            "px.ads.linkedin.com",
            "analytics.twitter.com",
            "hotjar.com",
            "criteo.com",
            "taboola.com",
            "outbrain.com",
            "connect.facebook.net",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        let block_substrings = [
            "/pagead/",
            "/ptracking",
            "/api/stats/ads",
            "/log_ad",
            "/get_midroll_",
            "/watch7_ad",
            "/ads/measurement",
            "googleads",
            "adbreak",
            "youtube.com/pagead/",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();

        Self {
            block_host_suffixes,
            block_substrings,
            custom_block: Vec::new(),
            custom_allow: Vec::new(),
        }
    }

    pub fn parse_custom_rules(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        for line in text.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('!') || t.starts_with('#') {
                continue;
            }
            if t.contains("##") || t.contains("#@#") || t.contains("#$#") {
                continue;
            }
            if parse_single_rule(t).is_some() {
                out.push(t.to_string());
            }
        }
        out
    }

    pub fn with_custom_rules(&self, rules: &[String]) -> Self {
        let mut next = self.clone();
        for raw in rules {
            let t = raw.trim();
            if t.is_empty() || t.starts_with('!') || t.starts_with('#') || t.contains("##") || t.contains("#@#") {
                continue;
            }
            let is_allow = t.starts_with("@@");
            if let Some(rule) = parse_single_rule(t) {
                if is_allow {
                    next.custom_allow.push(rule);
                } else {
                    next.custom_block.push(rule);
                }
            }
        }
        next
    }

    pub fn should_block(&self, url: &str) -> bool {
        let parsed = url::Url::parse(url).or_else(|_| url::Url::parse(&format!("https://{url}")));
        let (host, path_query) = match &parsed {
            Ok(u) => {
                let h = u.host_str().unwrap_or("").trim_end_matches('.').to_ascii_lowercase();
                let mut pq = u.path().to_string();
                if let Some(q) = u.query() {
                    pq.push('?');
                    pq.push_str(q);
                }
                (h, pq)
            }
            Err(_) => (String::new(), url.to_string()),
        };
        let full_lower_url = url.to_ascii_lowercase();
        let path_lc = path_query.to_ascii_lowercase();

        // Pure ad networks are never unblocked, even by `@@` rules.
        if is_pure_ad_host(&host) {
            return true;
        }

        // Explicit custom allow overrides.
        if self.custom_allow.iter().any(|r| rule_matches(r, &host, &full_lower_url)) {
            return false;
        }

        // Never break YouTube Music playback, search, login, static assets or media streams.
        if host == "accounts.google.com"
            || host == "play.google.com"
            || host == "ssl.gstatic.com"
            || host == "fonts.gstatic.com"
            || host == "googlevideo.com"
            || host.ends_with(".googlevideo.com")
            || ((host == "www.youtube.com" || host == "youtube.com") && path_lc.starts_with("/youtubei/"))
        {
            return false;
        }

        if self.block_host_suffixes.iter().any(|s| host_matches_suffix(&host, s)) {
            return true;
        }

        if self.block_substrings.iter().any(|s| path_lc.contains(s.as_str()) || full_lower_url.contains(s.as_str())) {
            return true;
        }

        if host == "music.youtube.com" || ((host == "www.youtube.com" || host == "youtube.com") && path_lc.starts_with("/youtubei/")) {
            return false;
        }

        if path_lc.contains("/ad/")
            && (host.contains("doubleclick") || host.contains("googlesyndication") || host.contains("googleads"))
        {
            return true;
        }

        self.custom_block.iter().any(|r| rule_matches(r, &host, &full_lower_url))
    }

    pub fn cosmetic_script() -> &'static str {
        r#"(function () {
    'use strict';
    if (window.__svaraCosmeticLoaded) { return; }
    window.__svaraCosmeticLoaded = true;

    var AD_SELECTORS = [
        'ytd-ad-slot-renderer',
        'ytd-display-ad-renderer',
        'ytmusic-promoted-section-renderer',
        '.ytd-ad-slot-renderer',
        '[aria-label="Advertisement"]',
        '.ytp-ad-overlay-container',
        '.ytp-ad-text',
        'ytd-promoted-sparkles-web-renderer',
        'ytd-mealbar-promo-renderer',
        'ytd-banner-promo-renderer',
        '.ytp-ad-banner-container'
    ];

    function ensureStyle() {
        var style = document.getElementById('svara-adblock-style');
        if (!style) {
            style = document.createElement('style');
            style.id = 'svara-adblock-style';
            (document.head || document.documentElement).appendChild(style);
        }
        var css = AD_SELECTORS.join(',\n') + ' { display: none !important; visibility: hidden !important; height: 0 !important; min-height: 0 !important; margin: 0 !important; padding: 0 !important; }\n';
        css += '.ytmusic-badge-renderer[data-svara-sponsor="1"] { display: none !important; }\n';
        if (style.textContent !== css) { style.textContent = css; }
    }

    function hideSponsorBadges() {
        var badges = document.querySelectorAll('ytmusic-badge-renderer, .badge, badge-shape');
        for (var i = 0; i < badges.length; i++) {
            var b = badges[i];
            var txt = (b.textContent || '').trim();
            if (/^(sponsored|sponsor|promoted|ad)$/i.test(txt)) {
                b.setAttribute('data-svara-sponsor', '1');
                b.style.setProperty('display', 'none', 'important');
            }
        }
    }

    function applyCosmetics() {
        ensureStyle();
        hideSponsorBadges();
    }

    applyCosmetics();
    var timer = null;
    var observer = new MutationObserver(function () {
        if (timer !== null) { return; }
        timer = setTimeout(function () {
            timer = null;
            applyCosmetics();
        }, 100);
    });
    if (document.documentElement) {
        observer.observe(document.documentElement, { childList: true, subtree: true });
    }
})();
"#
    }

    pub fn download_injector_script() -> &'static str {
        r#"(function () {
    'use strict';
    if (window.__svaraDlInjectorLoaded) {
        if (typeof window.SvaraRescanButtons === 'function') { window.SvaraRescanButtons(); }
        return;
    }
    window.__svaraDlInjectorLoaded = true;

    var ROW_ITEM_SELECTORS = [
        'ytmusic-list-item-renderer',
        'ytmusic-responsive-list-item-renderer',
        'ytd-playlist-video-renderer',
        'ytmusic-two-row-song-renderer'
    ].join(',');

    function showToast(message) {
        try {
            var existing = document.getElementById('svara-toast-container');
            if (!existing) {
                existing = document.createElement('div');
                existing.id = 'svara-toast-container';
                existing.setAttribute('data-svara-toast', '1');
                existing.style.cssText = 'position:fixed;left:50%;bottom:84px;transform:translateX(-50%);z-index:2147483647;display:flex;flex-direction:column;align-items:center;pointer-events:none;gap:8px;';
                (document.body || document.documentElement).appendChild(existing);
            }
            var toast = document.createElement('div');
            toast.textContent = String(message || '');
            toast.style.cssText = 'background:rgba(24,24,32,0.94);color:#ffffff;border-left:4px solid #ff4e6d;padding:10px 18px;border-radius:22px;font:14px/1.35 sans-serif;box-shadow:0 4px 18px rgba(0,0,0,0.4);max-width:82vw;word-break:break-word;transition:opacity 0.3s ease;opacity:1;';
            existing.appendChild(toast);
            setTimeout(function () {
                toast.style.opacity = '0';
                setTimeout(function () {
                    if (toast.parentNode) { toast.parentNode.removeChild(toast); }
                    if (existing && existing.childNodes.length === 0 && existing.parentNode) { existing.parentNode.removeChild(existing); }
                }, 350);
            }, 3200);
        } catch (e) {}
    }

    if (typeof window.SvaraNotify !== 'function') {
        window.SvaraNotify = showToast;
    }

    function extractVideoId(href) {
        if (!href) { return ''; }
        var m = href.match(/[?&]v=([^&#]+)/);
        if (m) { return decodeURIComponent(m[1]); }
        try {
            var u = new URL(href, location.href);
            return u.searchParams.get('v') || '';
        } catch (e) { return ''; }
    }

    function rowInfo(row, link) {
        var videoId = extractVideoId(link.getAttribute('href') || link.href || '');
        var title = (link.textContent || '').trim();
        if (!title) {
            var titleEl = row.querySelector('.title, a.yt-simple-endpoint[href*="watch?v="] span, yt-formatted-string[role="text"]');
            if (titleEl) { title = (titleEl.textContent || '').trim(); }
        }
        var artist = '';
        var subEls = row.querySelectorAll('.secondary-flex-columns, .subtitle, [class*="subtitle"]');
        if (subEls.length > 0) {
            artist = (subEls[0].textContent || '').replace(/\s+/g, ' ').trim();
        }
        if (!artist) {
            var all = row.querySelectorAll('a[href*="watch?v="], yt-formatted-string');
            var seenTitle = false;
            for (var i = 0; i < all.length; i++) {
                var t = (all[i].textContent || '').replace(/\s+/g, ' ').trim();
                if (!t) { continue; }
                if (t === title && !seenTitle) { seenTitle = true; continue; }
                if (t !== title) { artist = t; break; }
            }
        }
        var thumbnail = '';
        var imgs = row.querySelectorAll('img[src]');
        for (var j = 0; j < imgs.length; j++) {
            var src = imgs[j].getAttribute('src') || '';
            if (src && src.indexOf('data:') !== 0) { thumbnail = src; break; }
        }
        var durationText = '';
        var durEl = row.querySelector('[role="text"].duration, ytmusic-custom-thumb-renderer span, .duration, [class*="duration"]');
        if (durEl) { durationText = (durEl.textContent || '').trim(); }
        if (!durationText) {
            var dm = (row.textContent || '').match(/\b\d+:\d{2}(?::\d{2})?\b/);
            if (dm) { durationText = dm[0]; }
        }
        return { videoId: videoId, title: title, artist: artist, thumbnail: thumbnail, durationText: durationText };
    }

    var SVG_ICON = '<svg viewBox="0 0 24 24" width="19" height="19" aria-hidden="true" style="display:block;fill:#ffffff;"><path d="M12 3a1 1 0 0 1 1 1v9.59l3.3-3.3a1 1 0 1 1 1.4 1.42l-5 5a1 1 0 0 1-1.4 0l-5-5a1 1 0 1 1 1.4-1.42l3.3 3.3V4a1 1 0 0 1 1-1zm-7 15h14v2a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1v-2z"/></svg>';

    function attachToRow(row, index) {
        if (row.getAttribute('data-svara-row') === '1') { return; }
        if (row.querySelector('[data-svara-btn]')) {
            row.setAttribute('data-svara-row', '1');
            return;
        }
        var links = row.querySelectorAll('a[href*="watch?v="]');
        var link = null;
        for (var i = 0; i < links.length; i++) {
            if (extractVideoId(links[i].getAttribute('href') || links[i].href)) { link = links[i]; break; }
        }
        if (!link) { return; }
        var info = rowInfo(row, link);
        if (!info.videoId) { return; }

        var btn = document.createElement('button');
        btn.type = 'button';
        btn.id = 'svara-dl-' + info.videoId + '-' + index;
        btn.className = 'svara-dl-btn';
        btn.setAttribute('data-svara-btn', '1');
        btn.setAttribute('title', 'Save to Svara MP3');
        btn.setAttribute('aria-label', 'Save to Svara MP3');
        btn.innerHTML = SVG_ICON;
        btn.style.cssText = 'position:relative;z-index:6;display:inline-flex;align-items:center;justify-content:center;width:36px;height:36px;min-width:36px;margin:0 8px 0 6px;padding:0;border:none;border-radius:50%;background:#ff4e6d;color:#ffffff;box-shadow:0 2px 8px rgba(255,78,109,0.38);cursor:pointer;vertical-align:middle;flex-shrink:0;';

        btn.addEventListener('click', function (ev) {
            ev.preventDefault();
            ev.stopPropagation();
            if (ev.stopImmediatePropagation) { ev.stopImmediatePropagation(); }
            var payload = {
                type: 'yt_download_request',
                videoId: info.videoId,
                title: info.title,
                artist: info.artist,
                thumbnail: info.thumbnail,
                durationText: info.durationText,
                pageUrl: location.href
            };
            try {
                if (window.SvaraBridge && typeof window.SvaraBridge.postMessage === 'function') {
                    window.SvaraBridge.postMessage(JSON.stringify(payload));
                    window.SvaraNotify('Saving "' + (info.title || info.videoId) + '" to Svara MP3…');
                } else {
                    window.SvaraNotify('Svara bridge not ready');
                }
            } catch (err) {
                window.SvaraNotify('Download request failed');
            }
            return false;
        }, true);

        var host = row.querySelector('ytmusic-menu-renderer') || row.querySelector('div.secondary-flex-columns') || row.querySelector('.actions');
        if (host) {
            host.appendChild(btn);
        } else {
            // Fallback: place inline at end of row with non-overlapping right margin.
            btn.style.marginRight = '44px';
            row.appendChild(btn);
        }
        row.setAttribute('data-svara-row', '1');
    }

    function scan() {
        var nodes = document.querySelectorAll(ROW_ITEM_SELECTORS);
        var rows = [];
        for (var i = 0; i < nodes.length; i++) { rows.push(nodes[i]); }
        var shelves = document.querySelectorAll('ytmusic-shelf-renderer');
        for (var s = 0; s < shelves.length; s++) {
            if (!shelves[s].querySelector(ROW_ITEM_SELECTORS)) { rows.push(shelves[s]); }
        }
        for (var r = 0; r < rows.length; r++) {
            attachToRow(rows[r], r);
        }
    }

    window.SvaraRescanButtons = function () {
        scan();
    };

    scan();
    var debounceTimer = null;
    function scheduleScan() {
        if (debounceTimer !== null) { clearTimeout(debounceTimer); }
        debounceTimer = setTimeout(function () {
            debounceTimer = null;
            scan();
        }, 150);
    }

    var observer = new MutationObserver(function (mutations) {
        var relevant = false;
        for (var i = 0; i < mutations.length; i++) {
            var m = mutations[i];
            var target = m.target;
            if (target && target.nodeType === 1 && target.closest && target.closest('[data-svara-btn], [data-svara-toast]')) {
                continue;
            }
            var added = m.addedNodes || [];
            for (var j = 0; j < added.length; j++) {
                var n = added[j];
                if (n.nodeType === 1) {
                    if (n.hasAttribute && (n.hasAttribute('data-svara-btn') || n.hasAttribute('data-svara-toast'))) { continue; }
                    if (n.getAttribute && n.getAttribute('id') === 'svara-toast-container') { continue; }
                    relevant = true;
                    break;
                }
            }
            if (relevant) { break; }
        }
        if (relevant) { scheduleScan(); }
    });
    if (document.documentElement) {
        observer.observe(document.documentElement, { childList: true, subtree: true });
    }
})();
"#
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_known_ad_and_tracker_hosts() {
        let ad = AdBlocker::new();
        for url in [
            "https://doubleclick.net/ad",
            "https://pubads.g.doubleclick.net/gampad/ads",
            "https://googleads.g.doubleclick.net/pagead/id",
            "https://stats.g.doubleclick.net/j/collect",
            "https://pagead2.googlesyndication.com/pagead/ping",
            "https://adservice.google.com/ads",
            "https://googleadservices.com/pagead/conversion",
            "https://ads.youtube.com/ad",
            "https://www.youtube.com/pagead/interaction/",
            "https://px.ads.linkedin.com/collect",
            "https://analytics.twitter.com/1/i/adsct",
            "https://foo.hotjar.com/collect",
            "https://criteo.com/track",
            "https://taboola.com/pixel",
            "https://outbrain.com/log",
            "https://connect.facebook.net/en_US/fbevents.js",
            "https://www.youtube.com/api/stats/ads",
            "https://www.youtube.com/ptracking?foo=1",
            "https://music.youtube.com/log_ad?a=1",
            "https://www.youtube.com/get_midroll_ad",
            "https://www.youtube.com/watch7_adsense",
            "https://example.com/ads/measurement",
        ] {
            assert!(ad.should_block(url), "expected BLOCKED: {url}");
        }
    }

    #[test]
    fn never_blocks_ytm_playback_search_login_or_media() {
        let ad = AdBlocker::new();
        for url in [
            "https://music.youtube.com/",
            "https://music.youtube.com/youtubei/v1/browse?key=abc",
            "https://music.youtube.com/youtubei/v1/search?key=abc",
            "https://www.youtube.com/youtubei/v1/player?key=abc",
            "https://www.youtube.com/youtubei/v1/search",
            "https://accounts.google.com/signin/v2/identifier",
            "https://play.google.com/music",
            "https://ssl.gstatic.com/s2/music/music.ico",
            "https://fonts.gstatic.com/s/roboto/v30/font.woff2",
            "https://rr---sn-abc.googlevideo.com/videoplayback?expire=123&id=abc&itag=140",
            "https://redirector.googlevideo.com/videoplayback?itag=140",
            "https://music.youtube.com/watch?v=abc123",
            "https://lh3.googleusercontent.com/musicimage.jpg",
        ] {
            assert!(!ad.should_block(url), "expected ALLOWED: {url}");
        }
    }

    #[test]
    fn custom_rules_parse_and_apply_with_allow_overrides() {
        let text = r#"
! Comment line
# Another comment
||ads-custom.example.com^
||tracker.net^$third-party
banners.example.org
/path/to/promo
||example.com^##.ad-banner
##.sponsored
#@#.promo
/ad/[a-z]+/banner/
||example.net/^.*regex.*/
@@||allowme.example.com^
"#;
        let rules = AdBlocker::parse_custom_rules(text);
        assert!(rules.iter().any(|r| r == "||ads-custom.example.com^"));
        assert!(!rules.iter().any(|r| r.contains("##")));
        assert!(!rules.iter().any(|r| r.starts_with('!')));

        let ad = AdBlocker::new().with_custom_rules(&rules);
        assert!(ad.should_block("https://ads-custom.example.com/pixel.gif"));
        assert!(ad.should_block("https://sub.ads-custom.example.com/x"));
        assert!(ad.should_block("https://tracker.net/anywhere"));
        assert!(ad.should_block("https://banners.example.org/banner.js"));
        assert!(ad.should_block("https://cdn.test/path/to/promo?id=1"));

        let with_allow = ad.with_custom_rules(&["@@||allowme.example.com^".to_string()]);
        assert!(!with_allow.should_block("https://allowme.example.com/page"));
        // Allow rule on ad host from custom allow list:
        let unblock_ad_host = ad.with_custom_rules(&["@@||doubleclick.net^".to_string(), "@@||googlesyndication.com^".to_string()]);
        assert!(unblock_ad_host.should_block("https://pubads.g.doubleclick.net/gampad/ads"));
        assert!(unblock_ad_host.should_block("https://pagead2.googlesyndication.com/pagead/id"));
        // Custom block of a normal host can still be allowed via @@:
        let b = ad.with_custom_rules(&["@@||banners.example.org^".to_string()]);
        assert!(!b.should_block("https://banners.example.org/banner.js"));
    }

    #[test]
    fn scripts_contain_required_hooks_and_safe_js() {
        let cosmetic = AdBlocker::cosmetic_script();
        assert!(cosmetic.contains("ytd-ad-slot-renderer"));
        assert!(cosmetic.contains("ytmusic-promoted-section-renderer"));
        assert!(cosmetic.contains(".ytp-ad-overlay-container"));
        assert!(cosmetic.contains("MutationObserver"));

        let dl = AdBlocker::download_injector_script();
        assert!(dl.contains("yt_download_request"));
        assert!(dl.contains("Save to Svara MP3"));
        assert!(dl.contains("data-svara-btn"));
        assert!(dl.contains("SvaraRescanButtons"));
        assert!(dl.contains("SvaraNotify"));
        assert!(dl.contains("#ff4e6d"));
        assert!(dl.contains("stopPropagation()"));
        assert!(dl.contains("preventDefault()"));
        assert!(dl.contains("window.SvaraBridge.postMessage(JSON.stringify(payload))"));
    }
}

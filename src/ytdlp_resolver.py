"""Private, sequential --get-url server. All output stays in the parent's pipe."""

import contextlib
import io
import json
import sys
import time


def remember_player_scripts(ydl):
    """Keep YouTube's processed player script in memory between requests.

    Without it, every song that needs a JavaScript challenge re-processes the
    multi-megabyte player in a fresh JS runtime (~0.45 s). The cache lives only
    in this process, so nothing reaches the disk (--no-cache-dir still holds).
    Each processed player is ~4 MB, so only the most recent entries are kept
    when YouTube ships a new player mid-session.
    """
    from collections import OrderedDict

    from yt_dlp.cache import Cache
    try:
        from yt_dlp.extractor.youtube.jsc._builtin.ejs import EJSBaseJCP
    except ImportError:
        return  # Other yt-dlp versions keep their default behavior.

    class MemoryCache(Cache):
        enabled = True

        def __init__(self, ydl):
            super().__init__(ydl)
            self._entries = OrderedDict()

        def store(self, section, key, data, dtype='json'):
            self._entries[section, key] = data
            self._entries.move_to_end((section, key))
            while len(self._entries) > 8:
                self._entries.popitem(last=False)

        def load(self, section, key, dtype='json', default=None, *, min_ver=None):
            if (section, key) not in self._entries:
                return default
            self._entries.move_to_end((section, key))
            return self._entries[section, key]

    ydl.cache = MemoryCache(ydl)
    EJSBaseJCP._ENABLE_PREPROCESSED_PLAYER_CACHE = True


def report_player_response(ydl):
    """Return a function that reports what the player needs from the last
    request's player responses, which yt-dlp drops: the loudness YouTube sent
    for the selected audio format, so the player can level volume the way
    YouTube Music does, and the first caption tracks the player can fetch,
    which it validates.

    The returned function also forgets the request. Each field is None when
    it is missing or this yt-dlp version extracts differently.
    """
    import math
    from urllib.parse import parse_qs, urlsplit

    try:
        from yt_dlp.extractor.youtube import YoutubeIE
        extract_player_responses = YoutubeIE._extract_player_responses
    except (ImportError, AttributeError):
        # Another yt-dlp layout only loses levelling and captions, never the warm resolver.
        return lambda: {'loudness': None, 'captions': None}

    responses, selected = [], []
    process_info = ydl.process_info

    def remember_responses(self, *args, **kwargs):
        result = extract_player_responses(self, *args, **kwargs)
        try:
            responses[:] = result[0]
        except Exception:
            responses.clear()
        return result

    def remember_selection(info):
        selected[:] = [info]
        return process_info(info)

    YoutubeIE._extract_player_responses = remember_responses
    ydl.process_info = remember_selection

    def pick(fields, names):
        # NaN or Infinity would make the protocol line invalid JSON.
        return {name: float(fields[name]) for name in names
                if isinstance(fields.get(name), (int, float)) and not isinstance(fields[name], bool)
                and math.isfinite(fields[name])}

    def loudness():
        try:
            info = selected[0]
            audio = next(f for f in info.get('requested_formats') or [info] if f.get('acodec') != 'none')
            itag = parse_qs(urlsplit(audio['url']).query)['itag'][0]
            drc = 'drc' in audio['format_id'].split('-')
            for response in responses:
                data = response.get('streamingData') or {}
                for raw in (data.get('formats') or []) + (data.get('adaptiveFormats') or []):
                    if str(raw.get('itag')) == itag and bool(raw.get('isDrc')) == drc:
                        config = (response.get('playerConfig') or {}).get('audioConfig') or {}
                        return {
                            'audioConfig': pick(config, ('loudnessDb', 'trackAbsoluteLoudnessLkfs', 'loudnessTargetLkfs')),
                            'format': pick(raw, ('loudnessDb', 'trackAbsoluteLoudnessLkfs')),
                        }
        except Exception:
            pass
        return None

    def needs_po_token(track):
        # Like yt-dlp: these tracks return an empty body without a PO token, which the player can't supply.
        experiments = parse_qs(urlsplit(track.get('baseUrl') or '').query).get('exp', [])
        return any(name in ('xpe', 'xpv') for value in experiments for name in value.split(','))

    def captions():
        try:
            for response in responses:
                renderer = (response.get('captions') or {}).get('playerCaptionsTracklistRenderer') or {}
                if not renderer.get('captionTracks') or any(map(needs_po_token, renderer['captionTracks'])):
                    continue
                return {
                    'captionTracks': [{name: track.get(name) for name in ('baseUrl', 'languageCode', 'kind', 'name')}
                                      for track in renderer['captionTracks']],
                    'audioTracks': [{'defaultCaptionTrackIndex': track.get('defaultCaptionTrackIndex')}
                                    for track in renderer.get('audioTracks') or []][:1],
                }
        except Exception:
            pass
        return None

    def details():
        try:
            return {'loudness': loudness(), 'captions': captions()}
        finally:
            responses.clear()
            selected.clear()

    return details


SESSION_RETRIES = 2
SESSION_VERIFY_TTL = 15 * 60


def refuses(ydl, urls, *, now=time.monotonic):
    """Whether YouTube serves this guest session only the start of the stream.

    It does so for some sessions and most songs, so ask for the last byte.
    Once a guest session passes a real Range probe, skip re-probing until
    SESSION_VERIFY_TTL elapses, playback retries, or the session changes.
    """
    from urllib.parse import parse_qs, urlsplit

    from yt_dlp.networking import Request
    from yt_dlp.networking.exceptions import HTTPError

    verified_at = getattr(ydl, '_guest_verified_at', None)
    if verified_at is not None:
        if now() - verified_at < SESSION_VERIFY_TTL:
            return False
        ydl._guest_verified_at = None

    for url in urls:
        length = parse_qs(urlsplit(url).query).get('clen')
        if not length:
            continue
        try:
            last = int(length[0]) - 1
        except ValueError:
            continue
        if last < 0:
            continue
        try:
            ydl.urlopen(Request(url, headers={'Range': f'bytes={last}-{last}'}, extensions={'timeout': 1})).close()
        except HTTPError as error:
            if error.status == 403:
                ydl._guest_verified_at = None
                return True
            return False
        except Exception:
            return False  # Any other failure is the player's to report.
        ydl._guest_verified_at = now()
        return False
    return False


def replace_guest_session(ydl):
    ydl._guest_verified_at = None
    ydl.cookiejar.clear()
    for extractor in ydl._ies_instances.values():
        extractor._ready = False  # Sets its consent and language cookies again.


def main():
    # A standalone yt-dlp zipapp carries its own package. For script installs this
    # entry is ignored and the shebang's interpreter supplies the installed package.
    sys.path.insert(0, sys.argv.pop(1))

    protocol = sys.stdout
    output = io.StringIO()
    with contextlib.redirect_stdout(output):
        import yt_dlp
        from yt_dlp.globals import plugin_dirs
        from yt_dlp.networking.exceptions import TransportError
        from yt_dlp.plugins import load_all_plugins
        from yt_dlp.utils import DownloadError, ExtractorError

        def extract(ydl, player_response, request, signed_in):
            output.seek(0)
            output.truncate()
            ydl.params['format'] = request['format']
            ydl.format_selector = ydl.build_format_selector(request['format'])
            # A failed download must not poison later requests on this instance.
            ydl._download_retcode = 0
            failure = None
            try:
                status = ydl.download([request['url']])
                urls = output.getvalue().splitlines()
                if status != 0 or not urls:
                    urls = None
            except DownloadError as error:
                # Extractor diagnostics can contain cookies and signed URLs.
                urls = None
                cause = error.exc_info[1] if error.exc_info else None
                if isinstance(cause, ExtractorError):
                    cause = cause.cause
                message = str(error).lower()
                if isinstance(cause, TransportError):
                    failure = 'connection'
                # yt-dlp can't pass a guest through these checks. Only the verdict leaves.
                elif not signed_in and 'confirm your age' in message:
                    failure = 'age'
                elif not signed_in and 'not a bot' in message:
                    failure = 'bot'
            except Exception:
                urls = None
            # Always called, so one request's responses never reach the next.
            details = player_response()
            if urls:
                return {'urls': urls, **details}
            return {'urls': None, 'failure': failure}

        parsed = yt_dlp.parse_options(sys.argv[1:])
        # Each request has one URL. Keep the exception so we can classify its cause.
        parsed.ydl_opts['ignoreerrors'] = False
        # Match the CLI initialization order.
        plugin_dirs.value = parsed.options.plugin_dirs
        load_all_plugins()
        with yt_dlp.YoutubeDL(parsed.ydl_opts) as ydl:
            remember_player_scripts(ydl)
            player_response = report_player_response(ydl)
            signed_in = parsed.ydl_opts['allowed_extractors'] == ['^ytmusicaccount$']
            if signed_in:
                if (set(ydl._ies) != {'YtMusicAccount'}
                        or ydl.get_info_extractor('YtMusicAccount').IE_NAME != 'ytmusicaccount'):
                    raise RuntimeError('Account extractor is unavailable')
                # Its credentials arrive on stdin ahead of every request.
                ydl.get_info_extractor('YtMusicAccount')._account
            protocol.write('{"ready":true}\n')
            protocol.flush()
            for line in sys.stdin:
                try:
                    request = json.loads(line)
                    if request.get('verify'):
                        ydl._guest_verified_at = None
                    response = extract(ydl, player_response, request, signed_in)
                    for _ in range(SESSION_RETRIES):
                        if signed_in or not response['urls'] or not refuses(ydl, response['urls']):
                            break
                        replace_guest_session(ydl)
                        response = extract(ydl, player_response, request, signed_in)
                except Exception:
                    response = {'urls': None}
                protocol.write(json.dumps(response) + '\n')
                protocol.flush()


if __name__ == '__main__':
    main()

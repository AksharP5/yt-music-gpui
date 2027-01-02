"""Offline contract tests for the embedded extractor and installed yt-dlp."""

import importlib.util
import ctypes
import io
import json
import os
from pathlib import Path
from types import SimpleNamespace
import sys
import subprocess
import unittest
import urllib.request
import urllib.response
from email.message import Message
from unittest.mock import patch

zipapp = os.environ.get('YT_DLP_TEST_ZIPAPP')
if zipapp:
    sys.path.insert(0, zipapp)

import yt_dlp
from yt_dlp.extractor.youtube import YoutubeIE
from yt_dlp.globals import plugin_dirs
from yt_dlp.networking import Request
from yt_dlp.plugins import load_all_plugins
from yt_dlp.networking.exceptions import HTTPError
from yt_dlp.utils import DownloadError, ExtractorError

plugin_dirs.value = []
plugin_root = Path(sys.argv.pop(1))
server_script_path = Path(sys.argv.pop(1))
server_script = server_script_path.read_text()
# The arguments the app gives yt-dlp signed out and signed in, from extractor_arguments.
guest_arguments, account_arguments = json.loads(sys.argv.pop(1))
spec = importlib.util.spec_from_file_location("account_contract", plugin_root / "account/yt_dlp_plugins/extractor/account.py")
plugin = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plugin)
resolver_spec = importlib.util.spec_from_file_location("ytdlp_resolver", server_script_path)
resolver = importlib.util.module_from_spec(resolver_spec)
resolver_spec.loader.exec_module(resolver)


COOKIES = "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tINVENTED_COOKIE\n"


def credentials(account):
    """The line the app writes to the extractor's stdin."""
    return json.dumps({"cookies": COOKIES, "account": account}) + "\n"


class Probe(plugin.YtMusicAccountIE):
    def _get_sid_authorization_header(self, origin=None, user_session_id=None):
        return "INVENTED_AUTH_FOR_" + str(user_session_id)

    def _extract_response(self, **kwargs):
        self.response_args = kwargs
        return getattr(self, "synthetic_response", {"synthetic": True})


class AccountContract(unittest.TestCase):
    def extractor(self, delegated=None, *, stdin=None):
        account = {"authuser": "2", "delegated_session_id": delegated,
                   "data_sync_id": f"{delegated}||user" if delegated else "user||"}
        ydl = yt_dlp.YoutubeDL({"quiet": True}, auto_init=False)
        ydl.urlopen = lambda *_: self.fail("an offline test attempted a network request")
        ie = Probe(ydl)
        with patch.object(sys, "stdin", io.StringIO(credentials(account) if stdin is None else stdin)):
            try:
                ie._account
            except DownloadError:
                pass
        return ie

    @unittest.skipUnless(sys.platform == "linux", "Linux controls dumpability with prctl")
    def test_account_reader_disables_dumping(self):
        prctl = ctypes.CDLL(None).prctl
        self.assertEqual(prctl(4, 1, 0, 0, 0), 0)  # PR_SET_DUMPABLE
        self.assertEqual(self.extractor()._account["authuser"], 2)
        self.assertEqual(prctl(3, 0, 0, 0, 0), 0)  # PR_GET_DUMPABLE

    def test_nonzero_account_and_brand_reach_headers_and_context(self):
        for brand in [None, "brand"]:
            with self.subTest(brand=brand):
                ie = self.extractor(brand)
                ie._extract_player_response("web", "abcdefghijk", {}, {}, None, {}, None,
                                           ie._extract_data_sync_id(), None)
                headers = ie.response_args["headers"]
                self.assertEqual(headers["X-Goog-AuthUser"], 2)
                self.assertEqual(headers.get("X-Goog-PageId"), brand)
                self.assertEqual(headers["Authorization"], "INVENTED_AUTH_FOR_user")
                context = ie._extract_context({"INNERTUBE_CONTEXT": {
                    "client": {}, "user": {"onBehalfOfUser": "other-brand"}}})
                self.assertEqual(context["user"], {"onBehalfOfUser": brand} if brand else {})

    def test_downloaded_account_mismatches_are_rejected_without_disclosure(self):
        ie = self.extractor("brand")
        for field, value in [("SESSION_INDEX", 0), ("DELEGATED_SESSION_ID", "other-brand"),
                             ("USER_SESSION_ID", "other-user"), ("DATASYNC_ID", "other||account")]:
            html = "ytcfg.set(" + json.dumps({field: value}) + ");"
            with self.subTest(field=field), self.assertRaises(DownloadError) as caught:
                ie.extract_ytcfg("abcdefghijk", html)
            self.assertNotIn(str(value), str(caught.exception))
        with self.assertRaises(DownloadError):
            ie._extract_player_response("web", "abcdefghijk", {"SESSION_INDEX": 0},
                                       {}, None, {}, None, "brand||user", None)
        with self.assertRaises(DownloadError):
            ie._extract_data_sync_id({"responseContext": {
                "mainAppWebResponseContext": {"datasyncId": "other||account"}}})

    def test_every_youtube_request_has_the_bound_identity(self):
        for brand in [None, "brand"]:
            ie = self.extractor(brand)
            ie._set_cookie(".youtube.com", "SAPISID", "INVENTED_COOKIE", secure=True)
            ie._set_cookie(".youtube.com", "LOGIN_INFO", "INVENTED_LOGIN", secure=True)
            with patch.object(YoutubeIE, "_request_webpage", return_value=None) as parent:
                ie._request_webpage(Request("https://www.youtube.com/watch?v=abcdefghijk", headers={
                    "X-Goog-AuthUser": "0", "X-Goog-PageId": "other-brand"}), "abcdefghijk")
            headers = parent.call_args.args[0].headers
            self.assertEqual(str(headers["X-Goog-AuthUser"]), "2")
            self.assertEqual(headers.get("X-Goog-PageId"), brand)
            self.assertEqual(headers["Authorization"], "INVENTED_AUTH_FOR_user")

    def test_player_and_next_response_mismatches_are_fatal(self):
        responses = [
            {"responseContext": {"mainAppWebResponseContext": {"datasyncId": "other||account"}}},
            {"responseContext": {"mainAppWebResponseContext": {"loggedOut": True}}},
            {"LOGGED_IN": False},
        ]
        ie = self.extractor("brand")
        for response in responses:
            ie.synthetic_response = response
            with self.assertRaises(DownloadError) as caught:
                ie._extract_player_response("web", "abcdefghijk", {}, {}, None, {}, None, "brand||user", None)
            self.assertNotIsInstance(caught.exception, ExtractorError)
            with patch.object(YoutubeIE, "_extract_response", return_value=response):
                with self.assertRaises(DownloadError):
                    plugin.YtMusicAccountIE._extract_response(ie, item_id="abcdefghijk", query={}, ep="next")

    def test_formats_require_identity_confirmed_by_downloaded_data(self):
        ie = self.extractor("brand")
        formats = {"formats": [{"url": "https://media.invalid/synthetic"}]}
        # Our own request hints are not server confirmation.
        ie.generate_api_headers(ytcfg={"DATASYNC_ID": "brand||user"})
        with patch.object(YoutubeIE, "_real_extract", return_value=formats):
            with self.assertRaises(DownloadError):
                ie._real_extract("https://music.youtube.com/watch?v=abcdefghijk")

        def confirmed_extract(ie, url):
            ie.extract_ytcfg("abcdefghijk", 'ytcfg.set({"DATASYNC_ID":"brand||user"});')
            return formats

        with patch.object(YoutubeIE, "_real_extract", new=confirmed_extract):
            self.assertEqual(ie._real_extract("https://music.youtube.com/watch?v=abcdefghijk"), formats)
        ie._server_identity_confirmed = False
        with patch.object(YoutubeIE, "_extract_player_responses", return_value=([
            {"responseContext": {"mainAppWebResponseContext": {"datasyncId": "brand||user"}}}], None)):
            ie._extract_player_responses([], "abcdefghijk", None, "web", {}, False)
        self.assertTrue(ie._server_identity_confirmed)

    def test_authenticated_transport_never_dispatches_a_redirect(self):
        requests = []

        class FakeHTTPS(urllib.request.HTTPSHandler):
            handler_order = 0

            def https_open(self, request):
                requests.append(request.full_url)
                headers = Message()
                headers["Location"] = "https://different.invalid/receive"
                response = urllib.response.addinfourl(io.BytesIO(), headers, request.full_url, 302)
                response.msg = "Found"
                return response

        class OfflineRH(plugin._AccountUrllibRH):
            def _create_instance(self, *args, **kwargs):
                opener = super()._create_instance(*args, **kwargs)
                opener.add_handler(FakeHTTPS())
                return opener

        ydl = self.extractor()._downloader
        director = ydl.build_request_director([OfflineRH])
        try:
            with self.assertRaises(HTTPError):
                director.send(Request("https://www.youtube.com/youtubei/v1/player", headers={
                    "Authorization": "INVENTED_AUTH", "X-Goog-AuthUser": "2"}))
        finally:
            director.close()
        self.assertEqual(requests, ["https://www.youtube.com/youtubei/v1/player"])

    def test_credentials_load_into_memory_only(self):
        ie = self.extractor("brand")
        self.assertEqual(ie._account["data_sync_id"], "brand||user")
        self.assertEqual([cookie.value for cookie in ie.cookiejar], ["INVENTED_COOKIE"])
        self.assertIsNone(ie._downloader.params.get("cookiefile"))

    def test_missing_or_malformed_credentials_fail_before_network(self):
        account = {"authuser": "2", "delegated_session_id": None, "data_sync_id": "user||"}
        for stdin in ["", credentials(account)[:-1], "{}\n", "[]\n", "not json\n",
                      json.dumps({"cookies": COOKIES, "account": account, "extra": 1}) + "\n",
                      json.dumps({"cookies": None, "account": account}) + "\n",
                      credentials({**account, "authuser": "02x"}),
                      credentials({**account, "delegated_session_id": "other"}),
                      json.dumps({"cookies": "x" * (300 * 1024), "account": account}) + "\n"]:
            # A failed read is not cached; later calls must find nothing either.
            with self.subTest(stdin=stdin[:40]), patch.object(sys, "stdin", io.StringIO()):
                ie = self.extractor(stdin=stdin)
                with self.assertRaises(DownloadError):
                    ie._extract_session_index({})
                with self.assertRaises(DownloadError):
                    ie._request_webpage("https://www.youtube.com", "abcdefghijk")
                self.assertEqual(list(ie.cookiejar), [])
        with patch.object(plugin, "__version__", "unreviewed"):
            with self.assertRaises(DownloadError):
                self.extractor()._extract_session_index({})

    def test_disabled_plugin_cannot_fall_back_to_stock_extraction(self):
        code = """
import os
import sys

if zipapp := os.environ.get('YT_DLP_TEST_ZIPAPP'):
    sys.path.insert(0, zipapp)

from yt_dlp import YoutubeDL
from yt_dlp.globals import plugin_dirs
from yt_dlp.plugins import load_all_plugins
from yt_dlp.utils import DownloadError
plugin_dirs.value = [sys.argv[1]]
load_all_plugins()
with YoutubeDL({'quiet': True, 'allowed_extractors': ['^ytmusicaccount$']}) as ydl:
    assert not ydl._ies
    def no_network(*args, **kwargs):
        raise AssertionError('stock extraction attempted network access')
    ydl.urlopen = no_network
    try:
        ydl.extract_info('https://music.youtube.com/watch?v=abcdefghijk', download=False)
    except DownloadError:
        pass
    else:
        raise AssertionError('missing plugin did not fail closed')
"""
        result = subprocess.run([sys.executable, "-B", "-c", code, str(plugin_root)],
                                env={**os.environ, "YTDLP_NO_PLUGINS": "1"}, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr.decode())

    def test_account_arguments_load_only_the_account_extractor(self):
        _, opts, _, params = yt_dlp.parse_options([
            "--ignore-config", "--no-plugin-dirs", "--plugin-dirs", str(plugin_root),
            "--use-extractors", "^ytmusicaccount$"])
        self.assertEqual(opts.plugin_dirs, [str(plugin_root)])
        plugin_dirs.value = opts.plugin_dirs
        load_all_plugins()
        with yt_dlp.YoutubeDL(params) as ydl:
            self.assertEqual([ie.IE_NAME for ie in ydl._ies.values()], ["ytmusicaccount"])

    def test_app_arguments_request_a_tv_client_only_signed_in(self):
        # tv_samsung makes every signed-out play wait for a pre-roll ad (#246), and
        # tv_downgraded fails signed out but has the formats signed-in lookups need.
        for arguments, signed_in, premium in [(guest_arguments, False, False),
                                              (account_arguments, True, False),
                                              (account_arguments, True, True)]:
            _, _, _, params = yt_dlp.parse_options(arguments)
            ydl = yt_dlp.YoutubeDL(params, auto_init=False)
            for ie in [YoutubeIE(ydl), plugin.YtMusicAccountIE(ydl)]:
                # The app always passes Deno, so a JS runtime is available.
                ie._jsc_director = SimpleNamespace(providers={"deno": SimpleNamespace(is_available=lambda: True)})
                with self.subTest(ie=ie.IE_NAME, signed_in=signed_in, premium=premium), \
                        patch.object(type(ie), "is_authenticated", signed_in):
                    clients = ie._get_requested_clients("https://music.youtube.com/watch?v=abcdefghijk", {}, premium)
                    self.assertNotIn("tv_samsung", clients)
                    self.assertEqual("tv_downgraded" in clients, signed_in, clients)
                    self.assertIn("visionos" if not signed_in else "web", clients)


class WarmServerContract(unittest.TestCase):
    ACCOUNT = credentials({"authuser": "2", "delegated_session_id": "brand", "data_sync_id": "brand||user"})

    def server(self, *, disabled=False, one_shot=False, response_hook='normal'):
        # Patch the remote boundary only. The real plugin still selects authority,
        # verifies each response, and must be discovered by the server's CLI setup.
        code = r"""
import sys
zipapp = sys.argv.pop(1)
response_hook = sys.argv.pop(1)
if zipapp:
    sys.path.insert(0, zipapp)
import yt_dlp
from yt_dlp.extractor.youtube import YoutubeIE
from yt_dlp.networking.exceptions import TransportError
from yt_dlp.utils import DownloadError, ExtractorError

def no_network(*args, **kwargs):
    raise AssertionError('offline contract attempted a network request')

yt_dlp.YoutubeDL.urlopen = no_network
YoutubeIE._real_initialize = lambda self: None
player_responses = ([{
    'streamingData': {'adaptiveFormats': [{'itag': 251, 'loudnessDb': 2.5}]},
    'playerConfig': {'audioConfig': {'loudnessDb': float('nan'), 'loudnessTargetLkfs': -14}},
}, {
    # Web clients' tracks need a PO token and come back empty without one.
    'captions': {'playerCaptionsTracklistRenderer': {
        'captionTracks': [{'baseUrl': 'https://www.youtube.com/api/timedtext?exp=xpo,xwmhp,xpe&lang=en',
                           'languageCode': 'en'}],
    }},
}, {
    'captions': {'playerCaptionsTracklistRenderer': {
        'captionTracks': [{'baseUrl': 'https://www.youtube.com/api/timedtext?lang=en', 'languageCode': 'en',
                           'name': {'runs': [{'text': 'English'}]}}],
        'audioTracks': [{'captionTrackIndices': [0], 'defaultCaptionTrackIndex': 0}],
    }},
}], None)

def extract_player_responses(self, *args, **kwargs):
    # Extraction can still unpack the pair, but the metadata hook cannot index it.
    return iter(player_responses) if response_hook == 'malformed' else player_responses

if response_hook == 'missing':
    del YoutubeIE._extract_player_responses
else:
    YoutubeIE._extract_player_responses = extract_player_responses

def extract(self, url):
    self.calls = getattr(self, 'calls', 0) + 1
    assert self.IE_NAME == 'ytmusicaccount'
    assert self._account['authuser'] == 2
    assert self._account['data_sync_id'] == 'brand||user'
    assert any(cookie.value == 'INVENTED_COOKIE' for cookie in self.cookiejar)
    assert not self._server_identity_confirmed, 'identity confirmation leaked across requests'
    if url.endswith('unreachable'):
        raise ExtractorError('Could not reach YouTube',
                             cause=TransportError('INVENTED_PRIVATE_DIAGNOSTIC'))
    if url.endswith('badbadbad00'):
        self._verify_server_identity({'DATASYNC_ID': 'other||account'})
    if not url.endswith('unconfirmed'):
        self._verify_server_identity({'DATASYNC_ID': 'brand||user'})
    # In the normal case only the first request has metadata to check for carryover.
    if response_hook != 'missing' and (self.calls == 1 or response_hook == 'malformed'):
        self._extract_player_responses()
    return {'id': 'abcdefghijk', 'title': 'Synthetic', 'formats': [
        {'format_id':'251', 'url':f'https://rr1.googlevideo.com/audio?itag=251&call={self.calls}',
         'ext':'webm', 'vcodec':'none', 'acodec':'opus'},
        {'format_id':'video', 'url':'https://rr1.googlevideo.com/video',
         'ext':'webm', 'vcodec':'vp9', 'acodec':'none', 'height':720}]}

YoutubeIE._real_extract = extract
if sys.argv[1] == 'one-shot':
    del sys.argv[1:3]
    sys.exit(yt_dlp.main(sys.argv[1:]))
exec(sys.argv.pop(1))
"""
        server = subprocess.Popen([sys.executable, '-I', '-B', '-u', '-c', code,
                                   zipapp or '', response_hook, 'one-shot' if one_shot else server_script,
                                   zipapp or 'unused-script',
                                   '--ignore-config', '--get-url', '--no-cache-dir', '--quiet', '--no-warnings',
                                   '--no-playlist', '--no-plugin-dirs', '--plugin-dirs', str(plugin_root),
                                   '--use-extractors', '^ytmusicaccount$',
                                   *(['--format', 'bestaudio', 'https://music.youtube.com/watch?v=abcdefghijk'] if one_shot else [])],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  text=True, env={**os.environ, **({'YTDLP_NO_PLUGINS': '1'} if disabled else {})})
        def cleanup():
            if server.poll() is None:
                server.kill()
            server.wait()
            for pipe in [server.stdin, server.stdout, server.stderr]:
                pipe.close()
        self.addCleanup(cleanup)
        return server

    def test_warm_server_uses_account_plugin_and_reuses_it_for_audio_and_video(self):
        server = self.server()
        requests = [
            {'url': 'https://music.youtube.com/watch?v=abcdefghijk', 'format': 'bestaudio'},
            {'url': 'https://music.youtube.com/watch?v=badbadbad00', 'format': 'bestaudio'},
            {'url': 'https://music.youtube.com/watch?v=unconfirmed', 'format': 'bestaudio'},
            {'url': 'https://music.youtube.com/watch?v=unreachable', 'format': 'bestaudio'},
            {'url': 'https://music.youtube.com/watch?v=abcdefghijk', 'format': 'bestvideo+bestaudio'},
        ]
        stdout, stderr = server.communicate(self.ACCOUNT + ''.join(json.dumps(request) + '\n' for request in requests), timeout=15)
        self.assertEqual(server.returncode, 0, stderr)
        self.assertEqual([json.loads(line) for line in stdout.splitlines()], [
            {'ready': True},
            {'urls': ['https://rr1.googlevideo.com/audio?itag=251&call=1'],
             'loudness': {'audioConfig': {'loudnessTargetLkfs': -14.0}, 'format': {'loudnessDb': 2.5}},
             'captions': {'captionTracks': [{'baseUrl': 'https://www.youtube.com/api/timedtext?lang=en',
                                             'languageCode': 'en', 'kind': None,
                                             'name': {'runs': [{'text': 'English'}]}}],
                          'audioTracks': [{'defaultCaptionTrackIndex': 0}]}},
            {'urls': None, 'failure': None}, {'urls': None, 'failure': None},
            {'urls': None, 'failure': 'connection'},
            {'urls': ['https://rr1.googlevideo.com/video', 'https://rr1.googlevideo.com/audio?itag=251&call=5'],
             'loudness': None, 'captions': None},
        ])
        self.assertNotIn('INVENTED_COOKIE', stdout)
        self.assertNotIn('other||account', stdout)
        self.assertNotIn('INVENTED_PRIVATE_DIAGNOSTIC', stdout)

    def test_warm_server_selects_urls_without_a_usable_player_response_hook(self):
        requests = [
            {'url': 'https://music.youtube.com/watch?v=abcdefghijk', 'format': 'bestaudio'},
            {'url': 'https://music.youtube.com/watch?v=dQw4w9WgXcQ', 'format': 'bestvideo+bestaudio'},
        ]
        for response_hook in ['missing', 'malformed']:
            with self.subTest(response_hook=response_hook):
                server = self.server(response_hook=response_hook)
                stdout, stderr = server.communicate(
                    self.ACCOUNT + ''.join(json.dumps(request) + '\n' for request in requests), timeout=15)
                self.assertEqual(server.returncode, 0, stderr)
                self.assertEqual([json.loads(line) for line in stdout.splitlines()], [
                    {'ready': True},
                    {'urls': ['https://rr1.googlevideo.com/audio?itag=251&call=1'],
                     'loudness': None, 'captions': None},
                    {'urls': ['https://rr1.googlevideo.com/video', 'https://rr1.googlevideo.com/audio?itag=251&call=2'],
                     'loudness': None, 'captions': None},
                ])

    def test_warm_server_refuses_startup_without_the_account_plugin(self):
        server = self.server(disabled=True)
        stdout, _ = server.communicate(self.ACCOUNT, timeout=15)
        self.assertNotEqual(server.returncode, 0)
        self.assertEqual(stdout, '')

    def test_warm_server_refuses_startup_without_credentials(self):
        server = self.server()
        request = json.dumps({'url': 'https://music.youtube.com/watch?v=abcdefghijk', 'format': 'bestaudio'})
        stdout, _ = server.communicate(request + '\n', timeout=15)
        self.assertNotEqual(server.returncode, 0)
        self.assertEqual(stdout, '')

    def test_warm_guest_retry_rechecks_a_verified_session_and_replaces_it_on_403(self):
        code = r"""
import io, itertools, sys
if zipapp := sys.argv.pop(1):
    sys.path.insert(0, zipapp)
import yt_dlp
from yt_dlp.extractor.youtube import YoutubeIE
from yt_dlp.networking.common import Response
from yt_dlp.networking.exceptions import HTTPError

visitors = itertools.count(1)
probes = []

def extract(self, url):
    cookies = self._get_cookies('https://www.youtube.com')
    assert 'SOCS' in cookies, 'a new session lost its consent cookie'
    if 'VISITOR_INFO1_LIVE' not in cookies:
        self._set_cookie('.youtube.com', 'VISITOR_INFO1_LIVE', str(next(visitors)))
    visitor = self._get_cookies('https://www.youtube.com')['VISITOR_INFO1_LIVE'].value
    song = self._match_id(url)
    return {'id': song, 'title': 'Synthetic', 'formats': [
        {'format_id': '251', 'url': f'https://rr1.googlevideo.com/audio?clen=100&song={song}&visitor={visitor}',
         'ext': 'webm', 'vcodec': 'none', 'acodec': 'opus'}]}

def urlopen(self, request):
    assert request.headers['Range'] == 'bytes=99-99'
    probes.append(request.url)
    refused = request.url.endswith('song=other000001&visitor=1')
    response = Response(io.BytesIO(b'0'), request.url, {}, status=403 if refused else 206)
    if refused:
        raise HTTPError(response)
    return response

YoutubeIE._real_extract = extract
yt_dlp.YoutubeDL.urlopen = urlopen
exec(sys.argv.pop(1))
assert probes == [
    'https://rr1.googlevideo.com/audio?clen=100&song=abcdefghijk&visitor=1',
    'https://rr1.googlevideo.com/audio?clen=100&song=other000001&visitor=1',
    'https://rr1.googlevideo.com/audio?clen=100&song=other000001&visitor=2',
], f'unexpected Range probes: {probes}'
"""
        first = {'url': 'https://music.youtube.com/watch?v=abcdefghijk', 'format': 'bestaudio'}
        other = {'url': 'https://music.youtube.com/watch?v=other000001', 'format': 'bestaudio'}
        requests = [first, other, {**other, 'verify': True}, other]
        server = subprocess.run([sys.executable, '-I', '-B', '-u', '-c', code, zipapp or '', server_script,
                                 zipapp or 'unused-script', '--ignore-config', '--get-url', '--no-cache-dir',
                                 '--quiet', '--no-warnings', '--no-playlist', '--no-plugin-dirs'],
                                input=''.join(json.dumps(request) + '\n' for request in requests),
                                capture_output=True, text=True, timeout=15)
        self.assertEqual(server.returncode, 0, server.stderr)
        self.assertEqual([json.loads(line).get('urls') for line in server.stdout.splitlines()], [
            None,
            ['https://rr1.googlevideo.com/audio?clen=100&song=abcdefghijk&visitor=1'],
            ['https://rr1.googlevideo.com/audio?clen=100&song=other000001&visitor=1'],
            ['https://rr1.googlevideo.com/audio?clen=100&song=other000001&visitor=2'],
            ['https://rr1.googlevideo.com/audio?clen=100&song=other000001&visitor=2'],
        ])

    def test_one_shot_cli_reads_the_same_credentials(self):
        server = self.server(one_shot=True)
        stdout, stderr = server.communicate(self.ACCOUNT, timeout=15)
        self.assertEqual(server.returncode, 0, stderr)
        self.assertEqual(stdout, 'https://rr1.googlevideo.com/audio?itag=251&call=1\n')


class GuestSessionProbeTests(unittest.TestCase):
    def fake_ydl(self, handler):
        calls = []

        class FakeCookieJar:
            def __init__(self):
                self.cleared = 0

            def clear(self):
                self.cleared += 1

        extractor = SimpleNamespace(_ready=True)

        def urlopen(request):
            calls.append((request.url, request.headers.get('Range')))
            return handler(request)

        ydl = SimpleNamespace(
            urlopen=urlopen,
            cookiejar=FakeCookieJar(),
            _ies_instances={'Youtube': extractor},
        )
        return ydl, calls, extractor

    def ok_response(self, request):
        from yt_dlp.networking.common import Response
        return Response(io.BytesIO(b'0'), request.url, {}, status=206)

    def http_error(self, request, status):
        from yt_dlp.networking.common import Response
        raise HTTPError(Response(io.BytesIO(b''), request.url, {}, status=status))

    def test_verified_session_skips_probes_within_ttl_and_reprobes_on_expiry(self):
        clock = [100.0]
        now = lambda: clock[0]
        ydl, calls, _ = self.fake_ydl(self.ok_response)
        url1 = 'https://rr1.googlevideo.com/audio?clen=100&song=1'
        url2 = 'https://rr1.googlevideo.com/audio?clen=200&song=2'
        url3 = 'https://rr1.googlevideo.com/audio?clen=300&song=3'

        self.assertFalse(resolver.refuses(ydl, [url1], now=now))
        self.assertEqual(calls, [(url1, 'bytes=99-99')])

        # Subsequent songs within the TTL skip the Range probe completely.
        clock[0] += resolver.SESSION_VERIFY_TTL - 1
        self.assertFalse(resolver.refuses(ydl, [url2], now=now))
        self.assertEqual(len(calls), 1)

        # Once the TTL expires, the next song re-probes and refreshes the verification timestamp.
        clock[0] += 1
        self.assertFalse(resolver.refuses(ydl, [url3], now=now))
        self.assertEqual(calls, [(url1, 'bytes=99-99'), (url3, 'bytes=299-299')])

        clock[0] += 60
        self.assertFalse(resolver.refuses(ydl, [url2], now=now))
        self.assertEqual(len(calls), 2)

    def test_403_and_replace_guest_session_clear_verified_state(self):
        clock = [10.0]
        now = lambda: clock[0]
        statuses = iter([206, 403, 206])

        def handler(request):
            status = next(statuses)
            if status == 403:
                self.http_error(request, 403)
            return self.ok_response(request)

        ydl, calls, extractor = self.fake_ydl(handler)
        url = 'https://rr1.googlevideo.com/audio?clen=50'

        self.assertFalse(resolver.refuses(ydl, [url], now=now))
        self.assertEqual(len(calls), 1)

        # Replacing the guest session clears cached verification, cookies, and extractor readiness.
        resolver.replace_guest_session(ydl)
        self.assertEqual(ydl.cookiejar.cleared, 1)
        self.assertFalse(extractor._ready)

        # A 403 response returns True and leaves the session unverified for the retry.
        self.assertTrue(resolver.refuses(ydl, [url], now=now))
        self.assertEqual(len(calls), 2)
        self.assertFalse(resolver.refuses(ydl, [url], now=now))
        self.assertEqual(len(calls), 3)

    def test_missing_clen_and_transient_errors_do_not_mark_session_verified(self):
        clock = [0.0]
        now = lambda: clock[0]
        outcomes = iter([TimeoutError('timed out'), 500, 206])

        def handler(request):
            outcome = next(outcomes)
            if isinstance(outcome, Exception):
                raise outcome
            if outcome == 500:
                self.http_error(request, 500)
            return self.ok_response(request)

        ydl, calls, _ = self.fake_ydl(handler)
        no_clen = 'https://rr1.googlevideo.com/live/index.m3u8'
        bad_clen = 'https://rr1.googlevideo.com/audio?clen=0'
        with_clen = 'https://rr1.googlevideo.com/audio?clen=120'

        # Missing or invalid clen never issues a probe and does not mark verified.
        self.assertFalse(resolver.refuses(ydl, [no_clen, bad_clen], now=now))
        self.assertEqual(calls, [])

        # Transient timeout does not mark verified.
        self.assertFalse(resolver.refuses(ydl, [with_clen], now=now))
        self.assertEqual(len(calls), 1)

        # Non-403 HTTP error does not mark verified.
        self.assertFalse(resolver.refuses(ydl, [with_clen], now=now))
        self.assertEqual(len(calls), 2)

        # First clean 206 marks verified, so the following song skips probing.
        self.assertFalse(resolver.refuses(ydl, [with_clen], now=now))
        self.assertEqual(len(calls), 3)
        self.assertFalse(resolver.refuses(ydl, [with_clen], now=now))
        self.assertEqual(len(calls), 3)


unittest.main()

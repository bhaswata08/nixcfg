// Read aloud: send the editor's selected text to the local Phonon TTS server
// (nixcfg configs/phonon-tts.nix) and play it back.
//
// The text goes up in chunks of a sentence or a few, and chunk i+1 is fetched
// while chunk i plays, the way tts.nvim does it. One request for a whole page
// would make you wait for the full synthesis before hearing anything, because
// fetch().blob() only resolves at the end of the response.
(function (window) {
	"use strict";

	var ENDPOINT = "http://127.0.0.1:8880/v1/audio/speech";
	var MAX_CHUNK = 300; // characters; ~1-2 sentences, ~0.5 s to synthesize
	var DEFAULT_SPEED = 1.6; // what the 2026-12-08 blind test settled on

	var plugin = window.Asc.plugin;
	var el = {};
	var session = null; // { abort: AbortController, audio: HTMLAudioElement, urls: [] }

	function loadSpeed() {
		try {
			var v = parseFloat(window.localStorage.getItem("readAloudSpeed"));
			if (v >= 0.5 && v <= 3) return v;
		} catch (e) {}
		return DEFAULT_SPEED;
	}

	function saveSpeed(v) {
		try { window.localStorage.setItem("readAloudSpeed", String(v)); } catch (e) {}
	}

	function setStatus(text) { el.status.textContent = text; }

	// Paragraphs, then sentences, then greedy packing up to MAX_CHUNK. A sentence
	// longer than MAX_CHUNK is cut at the last space before the limit.
	function chunk(text) {
		var out = [];
		text.split(/\n+/).forEach(function (para) {
			para = para.replace(/\s+/g, " ").trim();
			if (!para) return;
			var sentences = para.match(/[^.!?]+(?:[.!?]+["')\]]*|$)\s*/g) || [para];
			// Pieces keep their own trailing space, so "e.g. x" (split after "e.")
			// rejoins as it was written.
			var cur = "";
			var flush = function () { if (cur.trim()) out.push(cur.trim()); cur = ""; };
			sentences.forEach(function (s) {
				while (s.trim().length > MAX_CHUNK) {
					s = s.trim();
					var cut = s.lastIndexOf(" ", MAX_CHUNK);
					if (cut < MAX_CHUNK / 2) cut = MAX_CHUNK;
					flush();
					out.push(s.slice(0, cut).trim());
					s = s.slice(cut).trim() + " ";
				}
				if (cur && (cur + s).trim().length > MAX_CHUNK) flush();
				cur += s;
			});
			flush();
		});
		return out;
	}

	function synthesize(text, speed, signal) {
		return fetch(ENDPOINT, {
			method: "POST",
			headers: { "Content-Type": "application/json" },
			body: JSON.stringify({ input: text, speed: speed, response_format: "mp3", stream: false }),
			signal: signal
		}).then(function (r) {
			if (!r.ok) return r.text().then(function (t) { throw new Error("HTTP " + r.status + ": " + t); });
			return r.blob();
		}).then(function (blob) { return URL.createObjectURL(blob); });
	}

	function play(s, url) {
		return new Promise(function (resolve, reject) {
			s.audio.onended = resolve;
			s.audio.onerror = function () { reject(new Error("audio playback failed")); };
			s.onStop = resolve;
			s.audio.src = url;
			s.audio.play().catch(reject);
		});
	}

	function stop() {
		if (!session) return;
		var s = session;
		session = null;
		s.abort.abort();
		s.audio.pause();
		s.audio.removeAttribute("src");
		if (s.onStop) s.onStop();
		s.urls.forEach(function (u) { URL.revokeObjectURL(u); });
		el.stop.disabled = true;
		el.now.textContent = "";
		setStatus("Stopped");
	}

	function speak(text) {
		stop();
		var chunks = chunk(text || "");
		if (!chunks.length) { setStatus("Nothing selected"); return; }

		var s = { abort: new AbortController(), audio: new Audio(), urls: [], onStop: null };
		session = s;
		el.stop.disabled = false;
		var speed = parseFloat(el.speed.value);
		var fetchAt = function (i) {
			var p = synthesize(chunks[i], speed, s.abort.signal);
			p.then(function (u) { s.urls.push(u); }, function () {});
			return p;
		};

		var next = fetchAt(0);
		var i = 0;
		setStatus("Synthesizing…");
		(function step() {
			if (session !== s) return;
			next.then(function (url) {
				if (session !== s) return;
				if (i + 1 < chunks.length) next = fetchAt(i + 1);
				setStatus("Reading " + (i + 1) + " of " + chunks.length);
				el.now.textContent = chunks[i];
				return play(s, url).then(function () {
					URL.revokeObjectURL(url);
					i++;
					if (session !== s) return;
					if (i < chunks.length) step();
					else { session = null; el.stop.disabled = true; el.now.textContent = ""; setStatus("Done"); }
				});
			}).catch(function (e) {
				if (session !== s || e.name === "AbortError") return;
				stop();
				setStatus(e instanceof TypeError
					? "Can't reach the TTS server on 127.0.0.1:8880. Is phonon-tts running? (systemctl --user status phonon-tts)"
					: "Error: " + e.message);
			});
		})();
	}

	function speakSelection() {
		plugin.executeMethod("GetSelectedText", [{
			Numbering: false,
			Math: false,
			TableCellSeparator: "\n",
			ParaSeparator: "\n",
			TabSymbol: " "
		}], function (text) { speak(text); });
	}

	plugin.init = function () {
		el.speak = document.getElementById("speak");
		el.stop = document.getElementById("stop");
		el.speed = document.getElementById("speed");
		el.speedval = document.getElementById("speedval");
		el.status = document.getElementById("status");
		el.now = document.getElementById("now");

		el.speed.value = loadSpeed();
		el.speedval.textContent = parseFloat(el.speed.value).toFixed(1) + "×";
		el.speed.oninput = function () {
			el.speedval.textContent = parseFloat(el.speed.value).toFixed(1) + "×";
			saveSpeed(el.speed.value);
		};
		el.speak.onclick = speakSelection;
		el.stop.onclick = stop;
	};

	plugin.attachEvent("onContextMenuShow", function (options) {
		if (!options || options.type !== "Selection") return;
		plugin.executeMethod("AddContextMenuItem", [{
			guid: plugin.guid,
			items: [{ id: "readAloud", text: "Read aloud" }]
		}]);
	});
	plugin.attachContextMenuClickEvent("readAloud", speakSelection);

	plugin.button = function () { stop(); };

	plugin.onThemeChanged = function (theme) {
		plugin.onThemeChangedBase(theme);
	};
})(window);

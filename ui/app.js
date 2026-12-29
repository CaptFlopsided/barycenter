(() => {
  const invoke = (cmd, args = {}) => {
    if (window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === "function") {
      return window.__TAURI__.core.invoke(cmd, args);
    }
    return Promise.reject(new Error("Tauri bridge unavailable"));
  };

  const diag = (msg) => { invoke("ui_diag_log", { msg: String(msg) }).catch(() => {}); };
  window.addEventListener("error", (e) => diag("JS_ERROR: " + e.message + " @" + e.lineno));
  window.addEventListener("unhandledrejection", (e) => diag("UNHANDLED_REJ: " + e.reason));
  diag("UI_BOOT_OK tauri=" + !!(window.__TAURI__ && window.__TAURI__.core));
  let lastReplySpeech = "";
  let cachedLlmConfig = null;
  let voiceEnabled = true;
  let currentAudio = null;
  let speakingUiTimer = null;
  let recording = false;
  let transcribing = false;
  let micLevelTimer = null;

  const $ = (id) => document.getElementById(id);
  const toastEl = $("toast");
  let toastTimer = null;
  function showToast(msg) {
    if (!toastEl) return;
    toastEl.textContent = msg;
    toastEl.classList.add("show");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => toastEl.classList.remove("show"), 3600);
  }

  function setSpeakingUi(isSpeaking) {
    const stopBtn = $("btn-stop-voice");
    if (stopBtn) stopBtn.style.display = isSpeaking ? "inline-flex" : "none";
  }

  async function stopAllSpeech() {
    if (speakingUiTimer) { clearTimeout(speakingUiTimer); speakingUiTimer = null; }
    if (currentAudio) {
      try { currentAudio.pause(); } catch (_) {}
      currentAudio = null;
    }
    if (window.speechSynthesis) {
      try { window.speechSynthesis.cancel(); } catch (_) {}
    }
    try { await invoke("stop_speaking"); } catch (_) {}
    setSpeakingUi(false);
  }

  async function speakText(text) {
    const clean = (text || "").trim();
    if (!clean || !voiceEnabled) return;
    await stopAllSpeech();
    setSpeakingUi(true);
    try {
      await invoke("speak_native", { text: clean, outputDeviceId: audioOutId, volume: audioOutVol });
      const estMs = Math.min(28000, Math.max(3000, clean.length * 65));
      clearTimeout(speakingUiTimer);
      speakingUiTimer = setTimeout(() => { speakingUiTimer = null; setSpeakingUi(false); }, estMs);
    } catch (e) {
      if (String(e) === "Muted") {
        setSpeakingUi(false);
        return;
      }
      try {
        const dataUrl = await invoke("speak_tts", { text: clean });
        currentAudio = new Audio(dataUrl);
        currentAudio.onended = () => setSpeakingUi(false);
        await currentAudio.play();
      } catch (_) {
        setSpeakingUi(false);
        if (window.speechSynthesis) {
          window.speechSynthesis.cancel();
          const u = new SpeechSynthesisUtterance(clean);
          u.rate = 1.02;
          window.speechSynthesis.speak(u);
        }
      }
    }
  }

  let assistantName = "Barycenter";
  let wakeWord = "barycenter";
  const VIEW_TITLES = {
    chat: "Chat",
    workspace: "Workspace & Coding Tools",
    fleet: "Services",
    catchup: "Catch Me Up",
    agent: "Agent Hub",
    subagents: "Sub-Agents",
    models: "Personality & Models",
    connect: "Connect Apps",
  };

  function applyAssistantIdentity(identity) {
    assistantName = (identity && identity.assistant_name) || "Barycenter";
    wakeWord = (identity && identity.wake_word) || assistantName.toLowerCase();
    window.__BARYCENTER_ASSISTANT_NAME = assistantName;
    document.title = assistantName;
    if ($("brand-title")) $("brand-title").textContent = assistantName;
    if ($("setup-title")) $("setup-title").textContent = "Welcome to " + assistantName;
    if ($("assistant-name")) $("assistant-name").value = assistantName;
    if ($("wake-word")) $("wake-word").value = wakeWord;
    if ($("setup-assistant-name") && !$("setup-assistant-name").dataset.touched) $("setup-assistant-name").value = assistantName;
    if ($("setup-wake-word") && !$("setup-wake-word").dataset.touched) $("setup-wake-word").value = wakeWord;
    const titleEl = $("view-title");
    if (titleEl && titleEl.textContent.endsWith(" Chat")) titleEl.textContent = assistantName + " Chat";
  }

  async function loadAssistantIdentity() {
    try {
      applyAssistantIdentity(await invoke("get_assistant_identity"));
    } catch (_) {
      applyAssistantIdentity({ assistant_name: "Barycenter", wake_word: "barycenter" });
    }
  }

  async function saveAssistantIdentity(name, wake) {
    const saved = await invoke("set_assistant_identity", {
      assistantName: name,
      wakeWord: wake || null,
    });
    applyAssistantIdentity(saved);
    return saved;
  }

  let currentAgentTab = "memory";

  function syncNavActive(name) {
    document.querySelectorAll(".nav-btn, .connect-btn").forEach((b) => {
      const tab = b.dataset.openAgentTab;
      if (tab) b.classList.toggle("active", name === "agent" && currentAgentTab === tab);
      else if (b.id === "nav-agent") b.classList.toggle("active", name === "agent" && currentAgentTab === "memory");
      else b.classList.toggle("active", b.dataset.view === name);
    });
  }

  function openAgentTab(tab) {
    currentAgentTab = tab || "memory";
    document.querySelectorAll("[data-agent-tab]").forEach((b) => b.classList.toggle("active", b.dataset.agentTab === currentAgentTab));
    document.querySelectorAll(".agent-pane").forEach((p) => p.classList.remove("active"));
    const pane = $("agent-pane-" + currentAgentTab);
    if (pane) pane.classList.add("active");
    if (currentAgentTab === "memory") loadMemories();
    if (currentAgentTab === "skills") loadSkills();
    if (currentAgentTab === "jobs") {
      const badge = $("jobs-badge");
      if (badge) { badge.textContent = "0"; badge.style.display = "none"; }
      loadJobs();
    }
    if (currentAgentTab === "extensions") loadExtensions();
    if (currentAgentTab === "runs") loadDurableRuns();
    syncNavActive("agent");
  }

  function setTelemetryModel(provider) {
    const label = String(provider || "ollama").toUpperCase();
    if ($("telem-model")) $("telem-model").textContent = label;
    if ($("telem-link")) $("telem-link").textContent = "Local · " + label;
  }

  function switchView(name) {
    document.querySelectorAll(".view").forEach((v) => v.classList.remove("active"));
    const target = $("view-" + name);
    if (target) target.classList.add("active");
    syncNavActive(name);
    const titleEl = $("view-title");
    if (titleEl) titleEl.textContent = name === "chat" ? (assistantName + " Chat") : (VIEW_TITLES[name] || assistantName);
    if (name === "fleet") loadFleet();
    if (name === "connect") { loadConnectApps(); }
    if (name === "models") { loadToolApprovals(); loadHarnessBridge(); loadLlmStatus(); loadIntegrations(); loadPersonality(); loadAssistantIdentity(); loadMicrophones(); loadDetectedBackends("settings-detect-chips"); loadAutostart(); loadPetMonitorSetting(); }
    if (name === "agent") { loadAgentHub(); }
    if (name === "subagents") { loadSubagents(); }
  }

  document.querySelectorAll("[data-view]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const view = btn.dataset.view;
      switchView(view);
      if (btn.dataset.openAgentTab) openAgentTab(btn.dataset.openAgentTab);
      else if (btn.id === "nav-agent") openAgentTab("memory");
      if (view === "chat" && !chatBusy) {
        loadSessionState(true);
      }
    });
  });

  $("btn-voice-toggle").addEventListener("click", () => {
    voiceEnabled = !voiceEnabled;
    $("btn-voice-toggle").textContent = "Voice: " + (voiceEnabled ? "ON" : "OFF");
    if (!voiceEnabled) stopAllSpeech();
    showToast(voiceEnabled ? "Voice enabled" : "Voice muted");
  });

  if ($("btn-stop-voice")) {
    $("btn-stop-voice").addEventListener("click", () => {
      stopAllSpeech();
      showToast("Voice stopped");
    });
  }

  // --- Native microphone + optional local speech-to-text ---
  async function loadMicrophones() {
    const sels = [$("mic-select"), $("chat-mic-select")].filter(Boolean);
    if (!sels.length) return;
    try {
      const [mics, status] = await Promise.all([
        invoke("list_microphones"),
        invoke("get_mic_status"),
      ]);
      for (const sel of sels) {
        sel.innerHTML = "";
        for (const m of mics) {
          const opt = document.createElement("option");
          opt.value = String(m.id);
          opt.textContent = m.name;
          if (m.id === status.selected_mic_id) opt.selected = true;
          sel.appendChild(opt);
        }
      }
      diag("MICS_LOADED count=" + mics.length + " selected=" + status.selected_mic_id);
    } catch (e) {
      diag("MIC_LIST_ERR: " + e);
      showToast("Mic list error: " + e);
    }
  }

  for (const selId of ["mic-select", "chat-mic-select"]) {
    const el = $(selId);
    if (el) {
      el.addEventListener("change", async () => {
        const micId = parseInt(el.value, 10);
        for (const otherId of ["mic-select", "chat-mic-select"]) {
          if ($(otherId)) $(otherId).value = String(micId);
        }
        try {
          await invoke("set_microphone", { micId });
          diag("MIC_SET=" + micId);
          showToast("Microphone switched");
        } catch (e) {
          showToast("Mic select error: " + e);
        }
      });
    }
  }

  function updateMicButtonUi(state, level = 0) {
    const btn = $("btn-mic");
    const bar = $("mic-level-bar");
    if (bar) {
      const pct = state === "recording" ? Math.max(8, Math.min(100, Math.round(level * 450))) : 4;
      bar.style.width = pct + "%";
    }
    if (!btn) return;
    btn.classList.remove("mic-recording", "mic-transcribing");
    if (state === "recording") {
      btn.classList.add("mic-recording");
      btn.textContent = "Listening...";
      btn.disabled = false;
    } else if (state === "transcribing") {
      btn.classList.add("mic-transcribing");
      btn.textContent = "Transcribing...";
      btn.disabled = true;
    } else if (state === "thinking") {
      btn.classList.add("mic-transcribing");
      btn.textContent = "Thinking...";
      btn.disabled = true;
    } else {
      btn.textContent = "Talk";
      btn.disabled = false;
    }
  }

  let vadHeardSpeech = false;
  let vadSilentTicks = 0;

  async function stopAndSendVoice() {
    if (!recording || transcribing) return;
    recording = false;
    transcribing = true;
    if (micLevelTimer) { clearInterval(micLevelTimer); micLevelTimer = null; }
    updateMicButtonUi("transcribing", 0);
    try {
      const res = await invoke("stop_and_transcribe");
      const transcript = (res && res.text ? res.text : "").trim();
      diag("STT_DONE engine=" + (res && res.engine) + " peak=" + (res && res.peak_rms) + " len=" + transcript.length);
      if (transcript) {
        $("chat-input").value = transcript;
        showToast("Heard: " + transcript);
        switchView("chat");
        updateMicButtonUi("thinking", 0);
        const sttMs = res && typeof res.stt_ms === "number" ? res.stt_ms : null;
        await sendChatMessage(transcript, { voice: true, sttMs });
      } else {
        showToast("No speech detected - try picking your active mic in the dropdown next to Talk.");
      }
    } catch (e) {
      diag("STT_ERR: " + e);
      showToast("Speech-to-text error: " + e);
    } finally {
      transcribing = false;
      updateMicButtonUi("idle", 0);
    }
  }

  async function toggleMicTalk() {
    if (transcribing) return;
    if (!recording) {
      try {
        await stopAllSpeech();
        await invoke("start_recording");
        recording = true;
        vadHeardSpeech = false;
        vadSilentTicks = 0;
        diag("REC_START");
        updateMicButtonUi("recording", 0.05);
        showToast("Listening... Speak now (auto-sends after a pause, or click Listening... to send).");
        if (micLevelTimer) clearInterval(micLevelTimer);
        micLevelTimer = setInterval(async () => {
          if (!recording) return;
          try {
            const st = await invoke("get_mic_status");
            if (!st.recording) {
              clearInterval(micLevelTimer);
              micLevelTimer = null;
              recording = false;
              updateMicButtonUi("idle", 0);
              return;
            }
            const lvl = st.level || 0;
            updateMicButtonUi("recording", lvl);
            if (lvl > 0.012) {
              vadHeardSpeech = true;
              vadSilentTicks = 0;
            } else if (vadHeardSpeech) {
              vadSilentTicks += 1;
              if (vadSilentTicks >= 6) { // ~480ms snappy silence end-of-speech
                stopAndSendVoice();
              }
            }
          } catch (_) {}
        }, 80);
      } catch (e) {
        recording = false;
        diag("REC_START_ERR: " + e);
        updateMicButtonUi("idle", 0);
        showToast("Mic error: " + e);
      }
    } else {
      await stopAndSendVoice();
    }
  }
  $("btn-mic").addEventListener("click", toggleMicTalk);

  // --- Screen Copilot ---
  async function runScreenCopilot(question) {
    switchView("chat");
    showToast("Capturing screen for vision...");
    try {
      const res = await invoke("screen_copilot", { question: question || null });
      const list = $("messages-list");
      $("hero-empty").style.display = "none";
      const div = document.createElement("div");
      div.className = "msg assistant";
      const meta = document.createElement("div");
      meta.className = "msg-meta";
      meta.textContent = assistantName.toUpperCase() + " SCREEN VISION  ·  " + res.model;
      const body = document.createElement("div");
      body.className = "msg-body";
      body.innerHTML = renderMarkdown(res.content || "");
      div.appendChild(meta);
      div.appendChild(body);
      list.appendChild(div);
      $("chat-scroll").scrollTop = $("chat-scroll").scrollHeight;
      lastReplySpeech = res.speech || res.content;
      speakText(lastReplySpeech);
    } catch (e) {
      showToast("Screen Vision: " + e);
    }
  }
  $("btn-screen-vision").addEventListener("click", () => runScreenCopilot(""));
  $("btn-catchup-screen").addEventListener("click", () => runScreenCopilot(""));
  window.addEventListener("keydown", (e) => {
    if (e.ctrlKey && e.altKey && e.key.toLowerCase() === "c") {
      e.preventDefault();
      runScreenCopilot("");
    } else if (e.ctrlKey && e.code === "Space") {
      e.preventDefault();
      toggleMicTalk();
    }
  });

  async function triggerMinimizeToPet() {
    try { await invoke("minimize_to_pet"); } catch (e) { showToast("Robot mode error: " + e); }
  }
  $("btn-minimize-pet").addEventListener("click", triggerMinimizeToPet);
  $("btn-top-robot").addEventListener("click", triggerMinimizeToPet);

  async function sendMedia(action) {
    try { showToast(await invoke("media_control", { action })); } catch (e) { showToast("Media: " + e); }
  }
  $("btn-media-prev").addEventListener("click", () => sendMedia("prev"));
  $("btn-media-play").addEventListener("click", () => sendMedia("play_pause"));
  $("btn-media-next").addEventListener("click", () => sendMedia("next"));

  document.querySelectorAll(".quick-card").forEach((card) => {
    card.addEventListener("click", () => {
      if (card.dataset.action === "open-workspace") return switchView("workspace");
      if (card.dataset.action === "open-connect") return switchView("connect");
      if (card.dataset.action === "screen-vision") return runScreenCopilot("");
      if (card.dataset.prompt) {
        $("chat-input").value = card.dataset.prompt;
        sendChatMessage(card.dataset.prompt);
      }
    });
  });

  document.querySelectorAll(".catchup-trigger").forEach((btn) => {
    btn.addEventListener("click", () => {
      switchView("chat");
      sendChatMessage(btn.dataset.prompt);
    });
  });
  $("btn-catchup-fleet").addEventListener("click", () => switchView("fleet"));

  let chatBusy = false;
  let stickToBottom = true;
  let lastUserPrompt = "";
  let streamBubble = null;
  let streamBody = null;
  let streamText = "";
  let streamRaf = 0;
  let streamListenersReady = false;

  function escapeHtml(s) {
    return String(s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function renderInlineMarkdown(src) {
    let s = escapeHtml(src);
    const codes = [];
    s = s.replace(/`([^`]+)`/g, (_, c) => {
      codes.push(c);
      return "\u0000C" + (codes.length - 1) + "\u0000";
    });
    s = s.replace(/\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)/g, '<a href="$2" class="md-link" target="_blank" rel="noopener noreferrer">$1</a>');
    s = s.replace(/\*\*([^*]+)\*\*/g, "<strong>$1</strong>");
    s = s.replace(/(^|[^*])\*([^*\n]+)\*/g, "$1<em>$2</em>");
    s = s.replace(/\u0000C(\d+)\u0000/g, (_, n) => "<code>" + codes[Number(n)] + "</code>");
    return s;
  }

  function renderMarkdown(src) {
    const text = String(src || "").replace(/\r\n/g, "\n");
    const lines = text.split("\n");
    const out = [];
    let i = 0;
    let para = [];
    let list = null;
    function flushPara() {
      if (para.length) {
        out.push("<p>" + para.map(renderInlineMarkdown).join("<br>") + "</p>");
        para = [];
      }
    }
    function flushList() {
      if (list) {
        out.push("<" + list.tag + ">" + list.items.map((it) => "<li>" + renderInlineMarkdown(it) + "</li>").join("") + "</" + list.tag + ">");
        list = null;
      }
    }
    while (i < lines.length) {
      const line = lines[i];
      const fence = line.match(/^```(\w*)\s*$/);
      if (fence) {
        flushPara(); flushList();
        const lang = fence[1] || "";
        const code = [];
        i += 1;
        while (i < lines.length && !/^```\s*$/.test(lines[i])) {
          code.push(lines[i]);
          i += 1;
        }
        if (i < lines.length) i += 1;
        const raw = code.join("\n");
        out.push(
          '<div class="code-block"><div class="code-block-bar"><span>' + escapeHtml(lang || "code") +
          '</span><button type="button" class="code-copy" data-code="' + escapeHtml(raw) + '">Copy</button></div><pre><code>' +
          escapeHtml(raw) + "</code></pre></div>"
        );
        continue;
      }
      const h = line.match(/^(#{1,3})\s+(.*)$/);
      if (h) {
        flushPara(); flushList();
        const lvl = h[1].length;
        out.push("<h" + (lvl + 2) + ">" + renderInlineMarkdown(h[2]) + "</h" + (lvl + 2) + ">");
        i += 1;
        continue;
      }
      const ul = line.match(/^\s*[-*]\s+(.*)$/);
      const ol = line.match(/^\s*\d+[.)]\s+(.*)$/);
      if (ul || ol) {
        flushPara();
        const tag = ul ? "ul" : "ol";
        if (!list || list.tag !== tag) {
          flushList();
          list = { tag, items: [] };
        }
        list.items.push((ul || ol)[1]);
        i += 1;
        continue;
      }
      if (!line.trim()) {
        flushPara(); flushList();
        i += 1;
        continue;
      }
      flushList();
      para.push(line);
      i += 1;
    }
    flushPara(); flushList();
    return out.join("");
  }

  function nearBottom(el) {
    return el.scrollHeight - el.scrollTop - el.clientHeight < 80;
  }

  function scrollChatIfPinned() {
    const sc = $("chat-scroll");
    if (stickToBottom) sc.scrollTop = sc.scrollHeight;
  }

  $("chat-scroll").addEventListener("scroll", () => {
    stickToBottom = nearBottom($("chat-scroll"));
  }, { passive: true });

  function messageActions(role, text, entryId) {
    const bar = document.createElement("div");
    bar.className = "msg-actions";
    const copy = document.createElement("button");
    copy.type = "button";
    copy.className = "msg-action";
    copy.textContent = "Copy";
    copy.addEventListener("click", async () => {
      try { await navigator.clipboard.writeText(text); showToast("Copied"); }
      catch (_) { showToast("Copy failed"); }
    });
    bar.appendChild(copy);
    if (role === "assistant") {
      const speak = document.createElement("button");
      speak.type = "button";
      speak.className = "msg-action";
      speak.textContent = "Speak";
      speak.addEventListener("click", () => {
        const prev = voiceEnabled;
        voiceEnabled = true;
        speakText(text).finally(() => { voiceEnabled = prev; });
      });
      bar.appendChild(speak);
    }
    if (entryId) {
      const fork = document.createElement("button");
      fork.type = "button";
      fork.className = "msg-action";
      fork.title = "Fork a new conversation branch from this message";
      fork.textContent = "Fork";
      fork.addEventListener("click", () => forkFromMessage(entryId));
      bar.appendChild(fork);
    }
    return bar;
  }

  function messageStamp(timestamp) {
    if (timestamp) return String(timestamp);
    try {
      return new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    } catch (_) {
      return "";
    }
  }

  function messageHeader(role, timestamp) {
    const who = role === "user" ? "USER" : role === "system" ? "SYSTEM" : (assistantName.toUpperCase() + " COORDINATOR");
    const stamp = messageStamp(timestamp);
    return stamp ? (who + "  ·  " + stamp) : who;
  }

  function buildMessageEl(m) {
    const role = m.role || "assistant";
    const div = document.createElement("div");
    div.className = "msg " + role;
    const body = document.createElement("div");
    body.className = "msg-body";
    const meta = document.createElement("div");
    meta.className = "msg-meta";
    meta.textContent = messageHeader(role, m.timestamp);
    if (role === "assistant") body.innerHTML = renderMarkdown(m.content || "");
    else body.textContent = m.content || "";
    div.appendChild(meta);
    if (Array.isArray(m.attachments) && m.attachments.length > 0) {
      const chips = document.createElement("div");
      chips.className = "msg-attachments";
      for (const att of m.attachments) {
        const chip = document.createElement("span");
        chip.className = "att-chip sent";
        chip.title = (att.kind || "file") + (att.truncated ? " (truncated in prompt; full text readable via tool)" : "");
        const icon = att.kind === "image" ? "\uD83D\uDDBC" : att.kind === "pdf" ? "\uD83D\uDCC4" : att.kind === "spreadsheet" ? "\uD83D\uDCCA" : "\uD83D\uDCCE";
        chip.textContent = icon + " " + (att.name || "file") + " \u00B7 " + formatAttachmentBytes(att.size_bytes || 0);
        chips.appendChild(chip);
      }
      div.appendChild(chips);
    }
    div.appendChild(body);
    if (role !== "system") div.appendChild(messageActions(role, m.content || "", m.id));
    return div;
  }

  function renderMessages(messages) {
    const list = $("messages-list");
    const hero = $("hero-empty");
    const pendingApprovals = chatBusy
      ? Array.from(list.querySelectorAll(".approval-card")).filter(card => card.querySelector(".approval-actions"))
      : [];
    streamBubble = null;
    streamBody = null;
    if (!messages || messages.length === 0) {
      hero.style.display = "block";
      list.innerHTML = "";
      return;
    }
    hero.style.display = "none";
    const frag = document.createDocumentFragment();
    let latestAssistant = null;
    for (const m of messages) {
      const el = buildMessageEl(m);
      if ((m.role || "assistant") === "assistant" && m.kind !== "compaction") latestAssistant = el;
      frag.appendChild(el);
    }
    if (latestAssistant) latestAssistant.classList.add("latest-assistant");
    list.innerHTML = "";
    list.appendChild(frag);
    if (pendingApprovals.length) {
      ensureStreamBubble();
      for (const card of pendingApprovals) streamApprovalsEl.appendChild(card);
    }
    stickToBottom = true;
    scrollChatIfPinned();
  }

  function appendUserBubble(text, attachments) {
    $("hero-empty").style.display = "none";
    $("messages-list").appendChild(buildMessageEl({ role: "user", content: text, timestamp: "", attachments: attachments || [] }));
    stickToBottom = true;
    scrollChatIfPinned();
  }

  const MAX_ATTACH_FILES = 10;
  const MAX_ATTACH_BYTES = 25 * 1024 * 1024;
  let pendingAttachments = [];

  function formatAttachmentBytes(bytes) {
    const n = Number(bytes) || 0;
    if (n >= 1024 * 1024 * 1024) return (n / (1024 * 1024 * 1024)).toFixed(2) + " GB";
    if (n >= 1024 * 1024) return (n / (1024 * 1024)).toFixed(1) + " MB";
    if (n >= 1024) return (n / 1024).toFixed(1) + " KB";
    return n + " B";
  }

  function renderPendingAttachments() {
    const bar = $("pending-attachments");
    if (!bar) return;
    bar.innerHTML = "";
    if (!pendingAttachments.length) {
      bar.style.display = "none";
      return;
    }
    bar.style.display = "flex";
    pendingAttachments.forEach((att, idx) => {
      const chip = document.createElement("span");
      chip.className = "att-chip pending";
      const label = document.createElement("span");
      label.className = "att-chip-label";
      label.textContent = "\uD83D\uDCCE " + att.name + " \u00B7 " + formatAttachmentBytes(att.size_bytes);
      const rm = document.createElement("button");
      rm.type = "button";
      rm.className = "att-chip-remove";
      rm.title = "Remove attachment";
      rm.textContent = "\u2715";
      rm.addEventListener("click", () => {
        pendingAttachments.splice(idx, 1);
        renderPendingAttachments();
      });
      chip.appendChild(label);
      chip.appendChild(rm);
      bar.appendChild(chip);
    });
  }

  function readFileAsBase64(file) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => {
        const res = String(reader.result || "");
        const comma = res.indexOf(",");
        resolve(comma >= 0 ? res.slice(comma + 1) : res);
      };
      reader.onerror = () => reject(new Error("Failed to read " + (file.name || "file")));
      reader.readAsDataURL(file);
    });
  }

  async function addPendingFiles(fileList) {
    const files = Array.from(fileList || []);
    if (!files.length) return;
    for (const file of files) {
      if (pendingAttachments.length >= MAX_ATTACH_FILES) {
        showToast("Max " + MAX_ATTACH_FILES + " files per message.");
        break;
      }
      if (file.size > MAX_ATTACH_BYTES) {
        showToast((file.name || "File") + " exceeds the 25 MB limit.");
        continue;
      }
      try {
        const data_b64 = await readFileAsBase64(file);
        const fallbackName = file.name && file.name.trim()
          ? file.name.trim()
          : ("pasted-" + new Date().toISOString().replace(/[:.]/g, "-") + "." + ((file.type && file.type.split("/")[1]) || "bin"));
        pendingAttachments.push({
          name: fallbackName,
          mime_type: file.type || "",
          size_bytes: file.size || 0,
          data_b64
        });
      } catch (err) {
        showToast("Could not read file: " + err);
      }
    }
    renderPendingAttachments();
  }

  let streamStepsEl = null;
  let streamApprovalsEl = null;
  function ensureStreamBubble() {
    if (streamBubble) return;
    streamBubble = document.createElement("div");
    streamBubble.className = "msg assistant streaming";
    const meta = document.createElement("div");
    meta.className = "msg-meta";
    meta.textContent = messageHeader("assistant", "");
    streamStepsEl = document.createElement("div");
    streamStepsEl.className = "agent-steps";
    streamApprovalsEl = document.createElement("div");
    streamBody = document.createElement("div");
    streamBody.className = "msg-body";
    streamBody.innerHTML = '<span class="thinking-dots" aria-label="Thinking"><i></i><i></i><i></i></span>';
    streamBubble.appendChild(meta);
    streamBubble.appendChild(streamStepsEl);
    streamBubble.appendChild(streamApprovalsEl);
    streamBubble.appendChild(streamBody);
    $("messages-list").appendChild(streamBubble);
    scrollChatIfPinned();
  }

  function upsertToolStepPill(step) {
    ensureStreamBubble();
    if (!streamStepsEl || !step || !step.id) return;
    let pill = streamStepsEl.querySelector('[data-step-id="' + step.id + '"]');
    if (!pill) {
      pill = document.createElement("span");
      pill.dataset.stepId = step.id;
      streamStepsEl.appendChild(pill);
    }
    const status = step.status || "running";
    pill.className = "tool-pill " + status;
    const ico = status === "done" ? "✓" : status === "error" || status === "denied" ? "✕" : status === "awaiting_approval" ? "!" : "⋯";
    const text = step.summary || step.tool || "tool";
    const autoIndex = text.lastIndexOf(" · Auto-approved (");
    if (autoIndex >= 0) {
      pill.textContent = ico + " " + text.slice(0, autoIndex);
      const note = document.createElement("span");
      note.className = "tool-auto-approved";
      note.textContent = text.slice(autoIndex + 3);
      pill.appendChild(note);
    } else {
      pill.textContent = ico + " " + text;
    }
    scrollChatIfPinned();
  }

  function renderApprovalCard(req) {
    ensureStreamBubble();
    if (!streamApprovalsEl || !req || !req.id) return;
    const card = document.createElement("div");
    card.className = "approval-card";
    card.dataset.approvalId = req.id;

    const title = document.createElement("div");
    title.className = "approval-card-title";
    title.textContent = "Permission requested: " + (req.summary || req.tool);

    const details = document.createElement("div");
    details.className = "approval-card-details";
    details.textContent = req.details || "";

    const actions = document.createElement("div");
    actions.className = "approval-actions";

    const btnApprove = document.createElement("button");
    btnApprove.type = "button";
    btnApprove.className = "primary-btn";
    btnApprove.textContent = "Approve";

    const btnAlways = document.createElement("button");
    btnAlways.type = "button";
    btnAlways.className = "ghost-btn approval-always-btn";
    btnAlways.textContent = req.always_label || ("Always Approve " + req.tool);

    const btnDeny = document.createElement("button");
    btnDeny.type = "button";
    btnDeny.className = "ghost-btn";
    btnDeny.textContent = "Deny";

    const buttons = [btnApprove, btnAlways, btnDeny];
    const resolve = async (approved, always = false) => {
      buttons.forEach(btn => { btn.disabled = true; });
      try {
        const resolved = always
          ? await invoke("approve_tool_call_always", { id: req.id })
          : await invoke("approve_tool_call", { id: req.id, approved });
        if (resolved === false) {
          title.textContent = "This approval request is no longer active: " + (req.summary || req.tool);
        } else {
          title.textContent = (always ? "Always approved: " : approved ? "Approved: " : "Denied: ") + (req.summary || req.tool);
          if (always) {
            loadToolApprovals();
  loadHarnessBridge();
            maybeShowAutoApproveTip("always");
          }
        }
        actions.remove();
        scope.remove();
      } catch (e) {
        buttons.forEach(btn => { btn.disabled = false; });
        showToast("Approval error: " + e);
      }
    };
    btnApprove.addEventListener("click", () => resolve(true));
    btnAlways.addEventListener("click", () => resolve(true, true));
    btnDeny.addEventListener("click", () => resolve(false));

    const scope = document.createElement("div");
    scope.className = "approval-scope";
    scope.textContent = req.always_description || "";

    actions.appendChild(btnApprove);
    if (req.always_label) actions.appendChild(btnAlways);
    actions.appendChild(btnDeny);
    card.appendChild(title);
    card.appendChild(details);
    card.appendChild(actions);
    if (req.always_label && req.always_description) card.appendChild(scope);
    streamApprovalsEl.appendChild(card);
    maybeShowAutoApproveTip("prompt");
    if (typeof card.scrollIntoView === "function") {
      card.scrollIntoView({ block: "nearest" });
    }
    scrollChatIfPinned();
  }

  function paintStream() {
    streamRaf = 0;
    if (!streamBody) return;
    if (!streamText) {
      streamBody.innerHTML = '<span class="thinking-dots" aria-label="Thinking"><i></i><i></i><i></i></span>';
    } else {
      streamBody.innerHTML = renderMarkdown(streamText) + '<span class="stream-caret"></span>';
    }
    scrollChatIfPinned();
  }

  function scheduleStreamPaint() {
    if (streamRaf) return;
    streamRaf = requestAnimationFrame(paintStream);
  }

  function setStreamingUi(on) {
    chatBusy = on;
    const send = $("btn-send");
    const stop = $("btn-stop-chat");
    if (send) send.style.display = on ? "none" : "";
    if (stop) stop.style.display = on ? "" : "none";
  }

  function autosizeComposer() {
    const el = $("chat-input");
    if (!el) return;
    el.style.height = "auto";
    el.style.height = Math.min(180, Math.max(42, el.scrollHeight)) + "px";
  }

  let streamSource = "ui";
  function bindStreamListeners() {
    if (streamListenersReady) return;
    const ev = window.__TAURI__ && window.__TAURI__.event;
    if (!ev || typeof ev.listen !== "function") return;
    streamListenersReady = true;
    ev.listen("chat-stream-start", (e) => {
      const payload = (e && e.payload) || {};
      streamSource = payload.source || "ui";
      if (streamSource === "handsfree") {
        if (payload.prompt) appendUserBubble(payload.prompt);
        streamBubble = null;
        streamBody = null;
        setStreamingUi(true);
      }
      streamText = "";
      ensureStreamBubble();
      scheduleStreamPaint();
    });
    ev.listen("chat-stream-reset", () => {
      streamText = "";
      scheduleStreamPaint();
    });
    ev.listen("chat-stream-delta", (e) => {
      const piece = typeof e.payload === "string" ? e.payload : "";
      if (!piece) return;
      ensureStreamBubble();
      streamText += piece;
      scheduleStreamPaint();
    });
    ev.listen("chat-stream-done", (e) => {
      if (streamSource !== "handsfree") {
        const reply = e && e.payload;
        if (reply && typeof reply.text === "string") {
          streamText = reply.text;
          if (streamRaf) { cancelAnimationFrame(streamRaf); streamRaf = 0; }
          if (streamBody) {
            streamBody.innerHTML = streamText ? renderMarkdown(streamText) : "";
          }
        }
        return;
      }
      if (streamRaf) { cancelAnimationFrame(streamRaf); streamRaf = 0; }
      streamBubble = null;
      streamBody = null;
      setStreamingUi(false);
      const reply = e && e.payload;
      if (reply && reply.messages) {
        lastReplySpeech = reply.speech || reply.text || "";
        renderMessages(reply.messages);
      }
    });
    ev.listen("chat-stream-error", (e) => {
      if (streamSource !== "handsfree") return;
      showChatError(e && e.payload ? e.payload : "Unknown error");
      streamBubble = null;
      streamBody = null;
      setStreamingUi(false);
    });
    ev.listen("voice-speaking", (e) => {
      setSpeakingUi(!!(e && e.payload));
    });
    ev.listen("agent-tool-step", (e) => {
      if (e && e.payload) {
        streamText = "";
        upsertToolStepPill(e.payload);
        scheduleStreamPaint();
      }
    });
    ev.listen("agent-approval-request", (e) => {
      if (e && e.payload) renderApprovalCard(e.payload);
    });
    ev.listen("harness-notify", (e) => {
      const n = e && e.payload;
      if (!n || !n.message) return;
      const prefix = n.title ? (n.title + ": ") : "";
      if (typeof showToast === "function") showToast(prefix + n.message);
    });
    ev.listen("job-completed", (e) => {
      const job = e && e.payload;
      if (!job) return;
      const badge = $("jobs-badge");
      if (badge) {
        const cur = parseInt(badge.textContent || "0", 10) || 0;
        badge.textContent = String(cur + 1);
        badge.style.display = "inline-block";
      }
      showToast("Scheduled job finished: " + job.name + " (" + (job.last_status || "done") + ")");
      if ($("view-agent") && $("view-agent").classList.contains("active")) {
        loadJobs();
      }
    });
  }

  function showChatError(error) {
    if (streamRaf) { cancelAnimationFrame(streamRaf); streamRaf = 0; }
    ensureStreamBubble();
    if (streamText) streamBody.innerHTML = renderMarkdown(streamText);
    else streamBody.textContent = "";
    const notice = document.createElement("div");
    notice.className = "chat-error";
    notice.setAttribute("role", "alert");
    notice.textContent = "Couldn't get a reply: " + String(error || "Unknown error");
    streamBody.appendChild(notice);
    for (const card of streamBubble.querySelectorAll(".approval-card")) {
      const actions = card.querySelector(".approval-actions");
      if (actions) actions.remove();
    }
    streamBubble.classList.remove("streaming");
    streamBubble.classList.add("latest-assistant");
    const previous = streamBubble.querySelector(".msg-actions");
    if (previous) previous.remove();
    streamBubble.appendChild(messageActions("assistant", streamBody.textContent || "", null));
    scrollChatIfPinned();
  }

  async function sendChatMessage(text, opts) {
    const rawPrompt = (text || "").trim();
    const attachmentsToSend = pendingAttachments.slice();
    if ((!rawPrompt && attachmentsToSend.length === 0) || chatBusy) return;
    const prompt = rawPrompt || "Please review the attached file(s).";
    const fromVoice = !!(opts && opts.voice);
    const shouldSpeak = fromVoice && voiceEnabled;
    const sttMs = opts && typeof opts.sttMs === "number" ? opts.sttMs : null;
    lastUserPrompt = prompt;
    const input = $("chat-input");
    input.value = "";
    pendingAttachments = [];
    renderPendingAttachments();
    autosizeComposer();
    appendUserBubble(prompt, attachmentsToSend.map(a => ({ name: a.name, size_bytes: a.size_bytes, kind: (a.mime_type || "").startsWith("image/") ? "image" : "file" })));
    streamText = "";
    streamBubble = null;
    ensureStreamBubble();
    setStreamingUi(true);
    input.focus();
    bindStreamListeners();
    try {
      const payloadAtts = attachmentsToSend.length
        ? attachmentsToSend.map(a => ({ name: a.name, mime_type: a.mime_type, data_b64: a.data_b64 }))
        : null;
      const reply = await invoke("send_chat_stream", { prompt, speak: shouldSpeak, sttMs, attachments: payloadAtts });
      if (!reply) throw new Error("Barycenter returned no response.");
      lastReplySpeech = reply.speech || reply.text || "";
      if (streamRaf) { cancelAnimationFrame(streamRaf); streamRaf = 0; }
      setStreamingUi(false);
      if (Array.isArray(reply.messages)) {
        renderMessages(reply.messages);
      } else if (reply.text) {
        ensureStreamBubble();
        streamBody.innerHTML = renderMarkdown(reply.text);
        streamBubble.classList.remove("streaming");
        streamBubble.classList.add("latest-assistant");
        streamBubble.appendChild(messageActions("assistant", reply.text, null));
      }
      if (reply.cancelled && !(reply.text || "").trim()) {
        ensureStreamBubble();
        streamBody.textContent = "Request cancelled.";
        streamBubble.classList.remove("streaming");
      } else if (!reply.cancelled && !(reply.text || "").trim()) {
        showChatError("Barycenter returned an empty response. Please try again.");
      }
    } catch (e) {
      showChatError(e);
      showToast("Chat error: " + e);
    } finally {
      setStreamingUi(false);
      input.focus();
    }
  }

  $("chat-form").addEventListener("submit", (e) => {
    e.preventDefault();
    sendChatMessage($("chat-input").value, { voice: false });
  });

  if ($("btn-attach") && $("chat-file-input")) {
    $("btn-attach").addEventListener("click", () => {
      if (chatBusy) return;
      $("chat-file-input").value = "";
      $("chat-file-input").click();
    });
    $("chat-file-input").addEventListener("change", (e) => {
      if (e.target && e.target.files && e.target.files.length) {
        addPendingFiles(e.target.files);
      }
    });
  }

  const chatViewEl = $("view-chat");
  if (chatViewEl) {
    let dragDepth = 0;
    chatViewEl.addEventListener("dragenter", (e) => {
      if (e.dataTransfer && Array.from(e.dataTransfer.types || []).includes("Files")) {
        e.preventDefault();
        dragDepth += 1;
        chatViewEl.classList.add("drag-over");
      }
    });
    chatViewEl.addEventListener("dragover", (e) => {
      if (e.dataTransfer && Array.from(e.dataTransfer.types || []).includes("Files")) {
        e.preventDefault();
        e.dataTransfer.dropEffect = "copy";
      }
    });
    chatViewEl.addEventListener("dragleave", () => {
      dragDepth = Math.max(0, dragDepth - 1);
      if (dragDepth === 0) chatViewEl.classList.remove("drag-over");
    });
    chatViewEl.addEventListener("drop", (e) => {
      e.preventDefault();
      dragDepth = 0;
      chatViewEl.classList.remove("drag-over");
      if (e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files.length) {
        addPendingFiles(e.dataTransfer.files);
      }
    });
  }

  $("chat-input").addEventListener("paste", (e) => {
    const dt = e.clipboardData;
    if (!dt) return;
    const files = [];
    if (dt.files && dt.files.length) {
      for (const f of dt.files) files.push(f);
    } else if (dt.items && dt.items.length) {
      for (const it of dt.items) {
        if (it.kind === "file") {
          const f = it.getAsFile();
          if (f) files.push(f);
        }
      }
    }
    if (files.length) {
      e.preventDefault();
      addPendingFiles(files);
    }
  });

  if ($("btn-stop-chat")) {
    $("btn-stop-chat").addEventListener("click", async () => {
      try { await invoke("cancel_chat"); } catch (_) {}
    });
  }

  $("chat-input").addEventListener("input", autosizeComposer);
  $("chat-input").addEventListener("keydown", (e) => {
    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      if (!chatBusy) sendChatMessage($("chat-input").value, { voice: false });
      return;
    }
    if (e.key === "ArrowUp" && !$("chat-input").value && lastUserPrompt) {
      e.preventDefault();
      $("chat-input").value = lastUserPrompt;
      autosizeComposer();
    }
  });

  $("messages-list").addEventListener("click", async (e) => {
    const copyBtn = e.target.closest && e.target.closest(".code-copy");
    if (copyBtn) {
      try {
        await navigator.clipboard.writeText(copyBtn.getAttribute("data-code") || "");
        copyBtn.textContent = "Copied";
        setTimeout(() => { copyBtn.textContent = "Copy"; }, 1200);
      } catch (_) {}
      return;
    }
    const link = e.target.closest && e.target.closest("a.md-link");
    if (link) {
      e.preventDefault();
      const href = link.getAttribute("href") || "";
      if (/^https?:\/\//i.test(href)) window.open(href, "_blank", "noopener");
    }
  });


  $("btn-speak-last").addEventListener("click", () => {
    if (!lastReplySpeech) return showToast("No reply to speak yet.");
    const prev = voiceEnabled;
    voiceEnabled = true;
    speakText(lastReplySpeech).finally(() => { voiceEnabled = prev; });
  });

  // --- Connect Apps ---
  async function loadConnectApps() {
    const grid = $("connect-apps-grid");
    try {
      const [apps, statuses] = await Promise.all([
        invoke("get_connect_apps"),
        invoke("get_connect_apps_status").catch(() => []),
      ]);
      const statusMap = {};
      for (const s of statuses || []) statusMap[s.id] = s;

      grid.innerHTML = "";
      for (const app of apps) {
        const st = statusMap[app.id];
        const unconfigured = st && /not configured/i.test(st.status_text || "");
        const statusHtml = st
          ? '<div class="' + (unconfigured ? "muted" : (st.connected ? "status-ok" : "status-err")) + '" style="font-size:12px;margin-bottom:4px;">' + (unconfigured ? "○ " : (st.connected ? "● " : "○ ")) + st.status_text + "</div>"
          : "";
        const card = document.createElement("div");
        card.className = "card";
        const secBtn = app.secondary_url
          ? '<button class="ghost-btn open-sec-btn" data-id="' + app.id + '">' + (app.secondary_label || "Settings") + "</button>"
          : "";
        card.innerHTML =
          '<div class="badge">' + app.category + "</div>" +
          "<h3>" + app.name + "</h3>" +
          statusHtml +
          '<p class="muted">' + app.description + "</p>" +
          '<div class="row" style="margin-top:auto;padding-top:8px;">' +
            '<button class="primary-btn open-app-btn" data-id="' + app.id + '">' + app.badge + "</button>" +
            secBtn +
          "</div>";
        grid.appendChild(card);
      }
      grid.querySelectorAll(".open-app-btn").forEach((b) => {
        b.addEventListener("click", async () => {
          try { showToast("Opened " + await invoke("open_connect_app", { appId: b.dataset.id, secondary: false })); }
          catch (e) { showToast("Open failed: " + e); }
        });
      });
      grid.querySelectorAll(".open-sec-btn").forEach((b) => {
        b.addEventListener("click", async () => {
          try { showToast("Opened " + await invoke("open_connect_app", { appId: b.dataset.id, secondary: true })); }
          catch (e) { showToast("Open failed: " + e); }
        });
      });
    } catch (e) {
      grid.innerHTML = "<div class='muted'>Could not load apps: " + e + "</div>";
    }
  }

  // --- Services ---
  async function loadFleet() {
    const grid = $("fleet-grid");
    grid.innerHTML = "<div class='muted'>Probing local services...</div>";
    try {
      const nodes = await invoke("probe_fleet");
      grid.innerHTML = "";
      for (const n of nodes) {
        const card = document.createElement("div");
        card.className = "card";
        const unconfigured = n.configured === false;
        const stateLabel = unconfigured ? "○ NOT CONFIGURED" : (n.online ? "● ONLINE" : "● OFFLINE");
        const stateClass = unconfigured ? "muted" : (n.online ? "status-ok" : "status-err");
        card.innerHTML =
          '<div class="badge">' + n.role + "</div>" +
          "<h3>" + n.name + "</h3>" +
          '<div class="' + stateClass + '">' + stateLabel + "</div>" +
          '<p class="muted" style="margin-top:6px;">' + n.host + " · " + n.detail + "</p>";
        grid.appendChild(card);
      }
    } catch (e) {
      grid.innerHTML = "<div class='muted'>Service probe failed: " + e + "</div>";
    }
  }
  $("btn-fleet-refresh").addEventListener("click", loadFleet);

  // --- Models & Personality ---
  function applySetupVisibility(needsSetup) {
    const banner = $("setup-banner");
    const modal = $("setup-modal");
    if (banner) banner.style.display = needsSetup ? "flex" : "none";
    if (needsSetup && modal && modal.dataset.dismissed !== "1") {
      modal.style.display = "flex";
      loadDetectedBackends("setup-detect-chips");
    }
  }

  async function loadLlmStatus() {
    try {
      const st = await invoke("get_llm_status");
      cachedLlmConfig = st.config;
      $("provider-pill").textContent = st.active_provider;
      setTelemetryModel(st.active_provider);
      if ($("llm-provider-select")) $("llm-provider-select").value = st.active_provider;
      if ($("llm-ollama-url")) $("llm-ollama-url").value = st.config.ollama.base_url;
      if ($("llm-ollama-model")) $("llm-ollama-model").value = st.config.ollama.model;
      if ($("llm-openai-model")) $("llm-openai-model").value = st.config.openai_api.model;
      if ($("llm-custom-url")) $("llm-custom-url").value = st.config.custom_openai.base_url;
      if ($("llm-custom-model")) $("llm-custom-model").value = st.config.custom_openai.model;
      applySetupVisibility(!!st.needs_setup);
      if ($("tool-step-limit-select")) {
        const limitVal = String(st.config.max_tool_rounds !== undefined ? st.config.max_tool_rounds : 100);
        const sel = $("tool-step-limit-select");
        if (!Array.from(sel.options).some((o) => o.value === limitVal)) {
          const opt = document.createElement("option");
          opt.value = limitVal;
          opt.textContent = limitVal + " rounds (Custom)";
          sel.appendChild(opt);
        }
        sel.value = limitVal;
      }
    } catch (e) {
      showToast("Model config load error: " + e);
    }
  }

  async function loadIntegrations() {
    try {
      const st = await invoke("get_integrations");
      if ($("int-ha-url")) $("int-ha-url").value = st.config.ha_url || "";
      if ($("int-stt-url")) $("int-stt-url").value = st.config.stt_url || "";
      if ($("int-tts-url")) $("int-tts-url").value = st.config.tts_url || "";
      if ($("int-vision-url")) $("int-vision-url").value = st.config.vision_url || "";
      if ($("int-vision-model")) $("int-vision-model").value = st.config.vision_model || "";
      if ($("int-status")) {
        $("int-status").textContent =
          "Home Assistant: " + (st.ha_configured ? (st.ha_has_token ? "configured" : "URL saved, token needed") : "Not configured") +
          " · STT: " + (st.stt_configured ? "configured" : "Not configured") +
          " · TTS: " + (st.tts_configured ? "configured" : "Not configured") +
          " · Vision: " + (st.vision_configured ? "configured" : "Not configured");
      }
    } catch (e) {
      if ($("int-status")) $("int-status").textContent = "Could not load integrations: " + e;
    }
  }

  $("btn-llm-save").addEventListener("click", async () => {
    if (!cachedLlmConfig) await loadLlmStatus();
    cachedLlmConfig.active_provider = $("llm-provider-select").value;
    cachedLlmConfig.ollama.base_url = $("llm-ollama-url").value.trim();
    cachedLlmConfig.ollama.model = $("llm-ollama-model").value.trim();
    if ($("llm-openai-model")) cachedLlmConfig.openai_api.model = $("llm-openai-model").value.trim();
    if ($("llm-custom-url")) cachedLlmConfig.custom_openai.base_url = $("llm-custom-url").value.trim();
    if ($("llm-custom-model")) cachedLlmConfig.custom_openai.model = $("llm-custom-model").value.trim();
    const openaiKey = $("llm-openai-key").value.trim();
    const customKey = $("llm-custom-key") ? $("llm-custom-key").value.trim() : "";
    try {
      const st = await invoke("set_llm_config", {
        config: cachedLlmConfig,
        openaiApiKey: openaiKey ? openaiKey : null,
        customApiKey: customKey ? customKey : null,
      });
      $("llm-openai-key").value = "";
      if ($("llm-custom-key")) $("llm-custom-key").value = "";
      $("provider-pill").textContent = st.active_provider;
      setTelemetryModel(st.active_provider);
      showToast("Model provider saved (" + st.active_provider + ")");
    } catch (e) {
      showToast("Save error: " + e);
    }
  });

  if ($("btn-int-save")) {
    $("btn-int-save").addEventListener("click", async () => {
      const token = $("int-ha-token") ? $("int-ha-token").value.trim() : "";
      try {
        await invoke("set_integrations", {
          config: {
            ha_url: ($("int-ha-url") && $("int-ha-url").value.trim()) || "",
            stt_url: ($("int-stt-url") && $("int-stt-url").value.trim()) || "",
            tts_url: ($("int-tts-url") && $("int-tts-url").value.trim()) || "",
            vision_url: ($("int-vision-url") && $("int-vision-url").value.trim()) || "",
            vision_model: ($("int-vision-model") && $("int-vision-model").value.trim()) || "",
          },
          haToken: token ? token : null,
        });
        if ($("int-ha-token")) $("int-ha-token").value = "";
        showToast("Integrations saved");
        loadIntegrations();
      } catch (e) {
        showToast("Integrations save error: " + e);
      }
    });
  }

  async function openFeedbackIssue(kind) {
    const status = $("community-status");
    try {
      await invoke("open_feedback_issue", { kind });
      if (status) status.textContent = kind === "bug" ? "Opened a pre-filled bug report." : "Opened a pre-filled feature request.";
      showToast(kind === "bug" ? "Opened bug report" : "Opened feature request");
    } catch (e) {
      if (status) status.textContent = "Could not open feedback page: " + e;
      showToast("Feedback error: " + e);
    }
  }

  if ($("btn-report-bug")) {
    $("btn-report-bug").addEventListener("click", () => openFeedbackIssue("bug"));
  }
  if ($("btn-request-feature")) {
    $("btn-request-feature").addEventListener("click", () => openFeedbackIssue("feature"));
  }
  if ($("btn-copy-diagnostics")) {
    $("btn-copy-diagnostics").addEventListener("click", async () => {
      const status = $("community-status");
      try {
        const report = await invoke("get_sanitized_diagnostics");
        await navigator.clipboard.writeText(report);
        if (status) status.textContent = "Sanitized diagnostics copied. Review them before sharing.";
        showToast("Sanitized diagnostics copied");
      } catch (e) {
        if (status) status.textContent = "Could not copy diagnostics: " + e;
        showToast("Diagnostics error: " + e);
      }
    });
  }

  $("btn-llm-test").addEventListener("click", async () => {
    const prov = $("llm-provider-select").value;
    $("llm-test-status").textContent = "Testing " + prov + "...";
    try {
      const res = await invoke("test_llm_provider", { provider: prov });
      $("llm-test-status").textContent = (res.ok ? "OK: " : "FAIL: ") + res.message + " (" + res.latency_ms + "ms)";
    } catch (e) {
      $("llm-test-status").textContent = "Test error: " + e;
    }
  });

  async function loadPersonality() {
    try {
      const p = await invoke("get_personality");
      ["humor", "honesty", "discretion"].forEach((k) => {
        $("slider-" + k).value = p[k];
        $("val-" + k).textContent = p[k] + "%";
      });
    } catch (_) {}
  }

  ["humor", "honesty", "discretion"].forEach((k) => {
    $("slider-" + k).addEventListener("input", () => {
      $("val-" + k).textContent = $("slider-" + k).value + "%";
    });
  });

  $("btn-save-personality").addEventListener("click", async () => {
    try {
      await saveAssistantIdentity(($("assistant-name") && $("assistant-name").value) || "Barycenter", ($("wake-word") && $("wake-word").value) || "");
      const saved = await invoke("set_personality", {
        settings: {
          humor: parseInt($("slider-humor").value, 10),
          honesty: parseInt($("slider-honesty").value, 10),
          sarcasm: 60,
          discretion: parseInt($("slider-discretion").value, 10),
        },
      });
      showToast("Personality updated (Humor " + saved.humor + "%, Honesty " + saved.honesty + "%)");
    } catch (e) {
      showToast("Personality save error: " + e);
    }
  });

  if ($("tool-step-limit-select")) {
    $("tool-step-limit-select").addEventListener("change", async () => {
      const val = parseInt($("tool-step-limit-select").value, 10);
      try {
        const st = await invoke("set_max_tool_rounds", { maxRounds: val });
        cachedLlmConfig = st.config;
        const label = val === 0 ? "Unlimited (loop breaker + Stop)" : val + " rounds";
        showToast("Tool-step limit set to " + label);
      } catch (e) {
        showToast("Tool-step limit error: " + e);
      }
    });
  }


  // --- Auto-approve tip popup ---
  // Shown at most once per app session when an approval prompt appears (or right
  // after Always Approve), only while Auto-Approve All Tools is off. "Don't show
  // again" is persisted in ui_prefs.json.
  let autoApproveTipShownThisSession = false;
  let autoApproveTipDismissedForever = null;
  let autoApproveTipTimer = null;

  async function autoApproveTipDismissed() {
    if (autoApproveTipDismissedForever !== null) return autoApproveTipDismissedForever;
    try {
      autoApproveTipDismissedForever = (await invoke("get_ui_pref", { key: "auto_approve_tip_dismissed" })) === true;
    } catch (_) {
      autoApproveTipDismissedForever = false;
    }
    return autoApproveTipDismissedForever;
  }

  function hideAutoApproveTip() {
    const tip = $("auto-approve-tip");
    if (tip) tip.hidden = true;
    clearTimeout(autoApproveTipTimer);
  }

  async function maybeShowAutoApproveTip(reason) {
    const tip = $("auto-approve-tip");
    if (!tip || autoApproveTipShownThisSession) return;
    autoApproveTipShownThisSession = true;
    if (await autoApproveTipDismissed()) return;
    let autoAll = false;
    try {
      const data = await invoke("list_tool_approvals");
      autoAll = !!(data && data.auto_approve_all);
    } catch (_) {}
    if (autoAll) {
      autoApproveTipShownThisSession = false;
      return;
    }
    if (autoApproveTipDismissedForever) return;
    tip.dataset.reason = reason || "prompt";
    tip.hidden = false;
    clearTimeout(autoApproveTipTimer);
    autoApproveTipTimer = setTimeout(hideAutoApproveTip, 20000);
    diag("AUTO_APPROVE_TIP_SHOWN reason=" + (reason || "prompt"));
  }

  function highlightAutoApproveToggle() {
    const toggle = $("tool-auto-approve-all");
    if (!toggle) return;
    const target = toggle.closest("label") || toggle;
    target.scrollIntoView({ block: "center", behavior: "smooth" });
    target.classList.remove("auto-approve-tip-highlight");
    void target.offsetWidth;
    target.classList.add("auto-approve-tip-highlight");
    setTimeout(() => target.classList.remove("auto-approve-tip-highlight"), 4000);
    try { toggle.focus({ preventScroll: true }); } catch (_) {}
  }

  if ($("auto-approve-tip-settings")) {
    $("auto-approve-tip-settings").addEventListener("click", () => {
      hideAutoApproveTip();
      switchView("models");
      setTimeout(highlightAutoApproveToggle, 150);
    });
    $("auto-approve-tip-never").addEventListener("click", async () => {
      hideAutoApproveTip();
      autoApproveTipDismissedForever = true;
      try { await invoke("set_ui_pref", { key: "auto_approve_tip_dismissed", value: true }); } catch (_) {}
    });
    $("auto-approve-tip-close").addEventListener("click", hideAutoApproveTip);
  }
  if ($("tool-auto-approve-all")) {
    $("tool-auto-approve-all").addEventListener("change", (e) => {
      if (e.target.checked) hideAutoApproveTip();
    });
  }

  // --- Tool Auto-Approvals ---
  let toolApprovalsBusy = false;
  function approvalRuleLabel(rule) {
    const scope = rule.scope || "";
    if (scope.startsWith("ssh:")) return "SSH · " + scope.slice(4);
    if (scope.startsWith("command:")) {
      return "Shell command · " + scope.slice(8).replace(/ #[0-9a-f]{64}$/, "");
    }
    if (scope) return rule.tool + " · " + scope;
    return rule.tool === "run_shell" ? "All shell commands" : "All " + rule.tool + " actions";
  }

  function renderToolApprovals(data) {
    const toggle = $("tool-auto-approve-all");
    const list = $("tool-approvals-list");
    const clear = $("btn-clear-tool-approvals");
    if (!toggle || !list || !clear) return;
    const rules = Array.isArray(data.rules) ? data.rules : [];
    toggle.checked = !!data.auto_approve_all;
    toggle.disabled = false;
    list.textContent = "";
    if (!rules.length) {
      const empty = document.createElement("div");
      empty.className = "muted tool-approvals-empty";
      empty.textContent = "No saved rules. Choose Always Approve on a tool request in Chat.";
      list.appendChild(empty);
    }
    for (const rule of rules) {
      const row = document.createElement("div");
      row.className = "tool-approval-row";
      const label = document.createElement("span");
      label.textContent = approvalRuleLabel(rule);
      label.title = label.textContent;
      const remove = document.createElement("button");
      remove.type = "button";
      remove.className = "ghost-btn session-btn";
      remove.textContent = "Remove";
      remove.addEventListener("click", () => changeToolApprovals("remove_tool_approval", { rule }));
      row.appendChild(label);
      row.appendChild(remove);
      list.appendChild(row);
    }
    clear.hidden = rules.length === 0;
    $("tool-approvals-status").textContent = "";
  }

  async function loadToolApprovals() {
    try {
      renderToolApprovals(await invoke("list_tool_approvals"));
    } catch (e) {
      const status = $("tool-approvals-status");
      if (status) status.textContent = "Could not load tool approvals: " + e;
    }
  }

  async function changeToolApprovals(command, args = {}) {
    if (toolApprovalsBusy) {
      await loadToolApprovals();
      return;
    }
    toolApprovalsBusy = true;
    try {
      renderToolApprovals(await invoke(command, args));
    } catch (e) {
      await loadToolApprovals();
      $("tool-approvals-status").textContent = "Could not save tool approvals: " + e;
    } finally {
      toolApprovalsBusy = false;
    }
  }

  $("tool-auto-approve-all").addEventListener("change", async (e) => {
    const enabled = !!e.target.checked;
    await changeToolApprovals("set_auto_approve_all", { enabled });
    showToast(enabled ? "Auto-Approve All Tools enabled" : "Auto-Approve All Tools disabled");
  });
  $("btn-clear-tool-approvals").addEventListener("click", () => {
    changeToolApprovals("clear_tool_approvals");
  });

  // --- Local Coding Harness Bridge (MCP & Plugins) ---
  let harnessBridgeState = null;

  function renderHarnessBridge(st) {
    harnessBridgeState = st;
    const toggle = $("harness-bridge-enabled");
    const portInput = $("harness-bridge-port");
    const badge = $("harness-bridge-badge");
    const status = $("harness-bridge-status");
    const copyUrl = $("btn-harness-copy-url");
    const copyTok = $("btn-harness-copy-token");
    if (!toggle || !portInput || !badge || !status) return;
    toggle.checked = !!st.enabled;
    portInput.value = String(st.port || 17321);
    if (st.running) {
      badge.textContent = "Running";
      status.textContent = "Listening on " + st.url + " (token stored in app data dir)";
    } else if (st.last_error) {
      badge.textContent = "Error";
      status.textContent = st.last_error;
    } else {
      badge.textContent = "Stopped";
      status.textContent = "Off by default. Toggle on to accept local loopback MCP and plugin connections.";
    }
    if (copyUrl) copyUrl.disabled = !st.enabled;
    if (copyTok) copyTok.disabled = !st.enabled;
  }

  async function loadHarnessBridge() {
    try {
      const st = await invoke("get_harness_bridge_status");
      renderHarnessBridge(st);
    } catch (e) {
      const status = $("harness-bridge-status");
      if (status) status.textContent = "Could not load harness bridge status: " + e;
    }
  }

  if ($("harness-bridge-enabled")) {
    $("harness-bridge-enabled").addEventListener("change", async (e) => {
      const enabled = !!e.target.checked;
      const portVal = parseInt(($("harness-bridge-port") && $("harness-bridge-port").value) || "17321", 10);
      try {
        const st = await invoke("set_harness_bridge_config", {
          enabled,
          port: Number.isFinite(portVal) ? portVal : 17321,
        });
        renderHarnessBridge(st);
        if (typeof showToast === "function") {
          showToast(enabled ? "Harness Bridge enabled on 127.0.0.1:" + st.port : "Harness Bridge stopped");
        }
      } catch (err) {
        await loadHarnessBridge();
        if ($("harness-bridge-status")) $("harness-bridge-status").textContent = "Error: " + err;
      }
    });
  }
  if ($("harness-bridge-port")) {
    $("harness-bridge-port").addEventListener("change", async () => {
      const enabled = !!($("harness-bridge-enabled") && $("harness-bridge-enabled").checked);
      const portVal = parseInt($("harness-bridge-port").value || "17321", 10);
      try {
        const st = await invoke("set_harness_bridge_config", {
          enabled,
          port: Number.isFinite(portVal) ? portVal : 17321,
        });
        renderHarnessBridge(st);
      } catch (err) {
        await loadHarnessBridge();
        if ($("harness-bridge-status")) $("harness-bridge-status").textContent = "Error: " + err;
      }
    });
  }
  if ($("btn-harness-copy-url")) {
    $("btn-harness-copy-url").addEventListener("click", async () => {
      const url = (harnessBridgeState && harnessBridgeState.url) || "http://127.0.0.1:17321/mcp";
      try {
        await navigator.clipboard.writeText(url);
        if (typeof showToast === "function") showToast("Copied MCP URL: " + url);
      } catch (_) {
        if ($("harness-bridge-status")) $("harness-bridge-status").textContent = "MCP URL: " + url;
      }
    });
  }
  if ($("btn-harness-copy-token")) {
    $("btn-harness-copy-token").addEventListener("click", async () => {
      try {
        const tok = await invoke("get_harness_bridge_token");
        await navigator.clipboard.writeText(tok);
        if (typeof showToast === "function") showToast("Copied Harness Bridge token to clipboard");
      } catch (err) {
        if ($("harness-bridge-status")) $("harness-bridge-status").textContent = "Could not copy token: " + err;
      }
    });
  }
  if ($("btn-harness-regen-token")) {
    $("btn-harness-regen-token").addEventListener("click", async () => {
      try {
        const st = await invoke("regenerate_harness_bridge_token");
        renderHarnessBridge(st);
        if (typeof showToast === "function") showToast("Regenerated Harness Bridge token");
      } catch (err) {
        if ($("harness-bridge-status")) $("harness-bridge-status").textContent = "Could not regenerate token: " + err;
      }
    });
  }


  // --- Workspace & Native Coding Tools ---
  $("btn-code-list").addEventListener("click", async () => {
    const dir = $("code-root-input").value.trim();
    try {
      const items = await invoke("code_list_dir", { path: dir, maxDepth: 2 });
      $("code-main-out").textContent = items.map((i) => (i.is_dir ? "[DIR]  " : "[FILE] ") + i.path).join("\n") || "(empty)";
    } catch (e) { $("code-main-out").textContent = "Error: " + e; }
  });
  $("btn-code-search").addEventListener("click", async () => {
    const dir = $("code-root-input").value.trim();
    const pattern = $("code-search-pattern").value.trim();
    if (!pattern) return showToast("Enter a search pattern first.");
    try {
      const hits = await invoke("code_search", { dir, pattern, maxResults: 80 });
      $("code-search-out").textContent = hits.map((h) => h.file + ":" + h.line + "  " + h.text).join("\n") || "(no matches)";
    } catch (e) { $("code-search-out").textContent = "Error: " + e; }
  });
  $("btn-code-read").addEventListener("click", async () => {
    const path = $("code-file-path").value.trim();
    if (!path) return showToast("Enter a file path first.");
    try {
      const res = await invoke("code_read_file", { path, offset: 1, limit: 250 });
      $("code-main-out").textContent = res.content;
    } catch (e) { $("code-main-out").textContent = "Error: " + e; }
  });
  $("btn-git-status").addEventListener("click", async () => {
    try {
      const out = await invoke("code_git_status", { repoDir: $("code-root-input").value.trim() });
      $("code-main-out").textContent = (out.stdout || out.stderr || "(clean)").trim();
    } catch (e) { $("code-main-out").textContent = "Git status error: " + e; }
  });
  $("btn-git-diff").addEventListener("click", async () => {
    try {
      const out = await invoke("code_git_diff", { repoDir: $("code-root-input").value.trim(), staged: false });
      $("code-main-out").textContent = (out.stdout || out.stderr || "(no unstaged diff)").trim();
    } catch (e) { $("code-main-out").textContent = "Git diff error: " + e; }
  });
  $("btn-git-log").addEventListener("click", async () => {
    try {
      const out = await invoke("code_git_log", { repoDir: $("code-root-input").value.trim(), limit: 15 });
      $("code-main-out").textContent = (out.stdout || out.stderr || "(no commits)").trim();
    } catch (e) { $("code-main-out").textContent = "Git log error: " + e; }
  });
  $("btn-code-run").addEventListener("click", async () => {
    const command = $("code-cmd-input").value.trim();
    const cwd = $("code-root-input").value.trim();
    if (!command) return;
    $("code-cmd-out").textContent = "Running: " + command + "...";
    try {
      const out = await invoke("code_run_command", { command, cwd, timeoutSecs: 90 });
      $("code-cmd-out").textContent = "[exit=" + out.exit_code + " · " + out.duration_ms + "ms]\n" + out.stdout + (out.stderr ? "\n--- STDERR ---\n" + out.stderr : "");
    } catch (e) { $("code-cmd-out").textContent = "Run error: " + e; }
  });

  // --- Time-of-day greeting (local time) ---
  function greetingForHour(hour) {
    if (hour >= 5 && hour <= 11) return "Good morning.";
    if (hour >= 12 && hour <= 16) return "Good afternoon.";
    return "Good evening.";
  }
  function updateGreeting() {
    const el = $("hero-greeting");
    if (!el) return;
    const text = greetingForHour(new Date().getHours());
    if (el.textContent !== text) el.textContent = text;
  }
  updateGreeting();
  setInterval(updateGreeting, 60000);
  window.addEventListener("focus", updateGreeting);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) updateGreeting(); });

  loadAssistantIdentity();
  loadLlmStatus();
  loadIntegrations();
  loadPersonality();
  loadToolApprovals();
  loadMicrophones();
  loadSubagents();
  invoke("get_messages").then(renderMessages).catch(() => {});

  function hideSetup() {
    if ($("setup-modal")) {
      $("setup-modal").style.display = "none";
      $("setup-modal").dataset.dismissed = "1";
    }
  }

  if ($("btn-open-setup")) {
    $("btn-open-setup").addEventListener("click", () => {
      if ($("setup-modal")) {
        $("setup-modal").dataset.dismissed = "0";
        $("setup-modal").style.display = "flex";
        loadDetectedBackends("setup-detect-chips");
      }
    });
  }
  if ($("btn-setup-skip")) {
    $("btn-setup-skip").addEventListener("click", async () => {
      try { await invoke("complete_setup"); } catch (_) {}
      hideSetup();
      if ($("setup-banner")) $("setup-banner").style.display = "none";
    });
  }
  function applyDetectedBackend(item, scope) {
    if (!item) return;
    if (item.kind === "llm") {
      const provider = item.provider || "custom_openai";
      if (scope === "setup") {
        if ($("setup-provider")) $("setup-provider").value = provider;
        if (provider === "ollama" && $("setup-ollama-url")) $("setup-ollama-url").value = item.base_url;
        if (provider === "custom_openai" && $("setup-custom-url")) $("setup-custom-url").value = item.base_url;
        if (provider === "ollama" && item.model_hint && $("setup-ollama-model") && !$("setup-ollama-model").value) $("setup-ollama-model").value = item.model_hint;
        if (provider === "custom_openai" && item.model_hint && $("setup-custom-model")) $("setup-custom-model").value = item.model_hint;
      } else {
        if ($("llm-provider-select")) $("llm-provider-select").value = provider;
        if (provider === "ollama" && $("llm-ollama-url")) $("llm-ollama-url").value = item.base_url;
        if (provider === "custom_openai" && $("llm-custom-url")) $("llm-custom-url").value = item.base_url;
      }
    } else if (item.kind === "stt" && $("int-stt-url")) {
      $("int-stt-url").value = item.base_url;
    } else if (item.kind === "tts" && $("int-tts-url")) {
      $("int-tts-url").value = item.base_url;
    }
    showToast("Selected " + item.label);
  }

  async function loadDetectedBackends(containerId) {
    const box = $(containerId);
    if (!box) return;
    box.innerHTML = "";
    try {
      const items = await invoke("detect_local_backends");
      if (!items.length) {
        box.innerHTML = '<span class="muted">No local servers detected yet.</span>';
        return;
      }
      const scope = containerId.indexOf("setup") === 0 ? "setup" : "settings";
      items.forEach((item) => {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "ghost-btn detect-chip";
        btn.textContent = item.label;
        btn.addEventListener("click", () => applyDetectedBackend(item, scope));
        box.appendChild(btn);
      });
    } catch (_) {
      box.innerHTML = '<span class="muted">Local server detection unavailable.</span>';
    }
  }

  function renderConnectionCheck(el, res) {
    if (!el || !res) return;
    const lines = [
      (res.llm_ok ? "PASS" : "FAIL") + " LLM: " + res.llm_message,
      (res.mic_ok ? "PASS" : "FAIL") + " Mic: " + res.mic_message,
      (res.tts_ok ? "PASS" : "FAIL") + " Voice: " + res.tts_message,
    ];
    if (res.hint) lines.push(res.hint);
    el.textContent = lines.join(" · ");
  }

  async function runConnectionTest(statusId) {
    const el = $(statusId);
    if (el) el.textContent = "Testing connection...";
    try {
      const res = await invoke("test_setup_connection");
      renderConnectionCheck(el, res);
      showToast(res.ok ? "Connection check passed" : "Connection check needs attention");
    } catch (e) {
      if (el) el.textContent = "Connection test error: " + e;
    }
  }

  async function loadAutostart() {
    const box = $("autostart-toggle");
    if (!box) return;
    try { box.checked = !!(await invoke("get_autostart")); } catch (_) {}
  }

  async function loadPetMonitorSetting() {
    const box = $("pet-all-monitors-toggle");
    if (!box) return;
    try { box.checked = !!(await invoke("get_pet_allow_all_monitors")); } catch (_) {}
  }

  if ($("pet-all-monitors-toggle")) {
    $("pet-all-monitors-toggle").addEventListener("change", async () => {
      const box = $("pet-all-monitors-toggle");
      try {
        const on = await invoke("set_pet_allow_all_monitors", { enabled: box.checked });
        box.checked = !!on;
        showToast(on ? "Companion can move across all monitors" : "Companion locked to the primary monitor");
      } catch (e) {
        showToast("Companion monitor setting error: " + e);
        loadPetMonitorSetting();
      }
    });
  }
  loadPetMonitorSetting();

  if ($("btn-setup-test")) {
    $("btn-setup-test").addEventListener("click", () => runConnectionTest("setup-status"));
  }
  if ($("btn-settings-test")) {
    $("btn-settings-test").addEventListener("click", () => runConnectionTest("settings-test-status"));
  }
  if ($("autostart-toggle")) {
    $("autostart-toggle").addEventListener("change", async () => {
      try {
        const on = await invoke("set_autostart", { enabled: $("autostart-toggle").checked });
        $("autostart-toggle").checked = !!on;
        showToast(on ? "Barycenter will run at login" : "Run at Login disabled");
      } catch (e) {
        showToast("Run at Login error: " + e);
        loadAutostart();
      }
    });
  }

  const SUBAGENT_TEMPLATES = {
    coding: {
      name: "Coding Helper",
      role: "Coding",
      instructions: "Help with local code reading, search, and small patches. Prefer read-only tools first. Explain the change briefly.",
    },
    research: {
      name: "Research Analyst",
      role: "Research",
      instructions: "Gather facts with web search and local notes. Cite sources in the reply and keep the summary short.",
    },
    writing: {
      name: "Writing Editor",
      role: "Writing",
      instructions: "Edit for clarity, tone, and brevity. Return the revised text and one sentence on what changed.",
    },
    gaming: {
      name: "Gaming & Discord Buddy",
      role: "Gaming",
      instructions: "Help with game launch names, Discord channel links, and short session plans. Do not request desktop control unless the user enables it.",
    },
  };

  document.querySelectorAll("[data-subagent-template]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const tpl = SUBAGENT_TEMPLATES[btn.dataset.subagentTemplate];
      if (!tpl) return;
      try {
        const saved = await invoke("save_subagent", {
          profile: {
            id: "",
            name: tpl.name,
            role: tpl.role,
            instructions: tpl.instructions,
            model_override: "",
            allow_desktop_control: false,
            messages: [],
            memories: [],
          },
        });
        selectedSubagentId = saved.id;
        if ($("subagent-name")) $("subagent-name").value = saved.name;
        if ($("subagent-role")) $("subagent-role").value = saved.role;
        if ($("subagent-instructions")) $("subagent-instructions").value = saved.instructions;
        showToast("Created " + saved.name);
        loadSubagents();
      } catch (e) {
        showToast("Template error: " + e);
      }
    });
  });

  if ($("btn-setup-save")) {
    $("btn-setup-save").addEventListener("click", async () => {
      if (!cachedLlmConfig) await loadLlmStatus();
      const provider = $("setup-provider").value;
      cachedLlmConfig.active_provider = provider;
      cachedLlmConfig.ollama.base_url = $("setup-ollama-url").value.trim() || "http://127.0.0.1:11434/v1";
      cachedLlmConfig.ollama.model = $("setup-ollama-model").value.trim() || "llama3.2";
      cachedLlmConfig.openai_api.model = $("setup-openai-model").value.trim() || "gpt-4o-mini";
      cachedLlmConfig.custom_openai.base_url = $("setup-custom-url").value.trim();
      cachedLlmConfig.custom_openai.model = $("setup-custom-model").value.trim();
      const openaiKey = $("setup-openai-key").value.trim();
      const customKey = $("setup-custom-key").value.trim();
      if ($("setup-status")) $("setup-status").textContent = "Saving...";
      try {
        await saveAssistantIdentity(
          ($("setup-assistant-name") && $("setup-assistant-name").value) || "Barycenter",
          ($("setup-wake-word") && $("setup-wake-word").value) || ""
        );
        await invoke("set_llm_config", {
          config: cachedLlmConfig,
          openaiApiKey: openaiKey ? openaiKey : null,
          customApiKey: customKey ? customKey : null,
        });
        const test = await invoke("test_llm_provider", { provider });
        await invoke("complete_setup");
        hideSetup();
        if ($("setup-banner")) $("setup-banner").style.display = "none";
        $("provider-pill").textContent = provider;
        setTelemetryModel(provider);
        if ($("setup-status")) $("setup-status").textContent = test.message;
        showToast(test.ok ? "Provider ready" : ("Saved. " + test.message));
        loadLlmStatus();
      } catch (e) {
        if ($("setup-status")) $("setup-status").textContent = "Setup error: " + e;
      }
    });
  }

  // --- Audio output device + volume ---
  let audioOutId = -1;
  let audioOutVol = 0.85;

  function syncOutputUi() {
    const pct = Math.round(audioOutVol * 100);
    for (const id of ["output-select", "chat-output-select"]) {
      if ($(id)) $(id).value = String(audioOutId);
    }
    for (const id of ["output-volume", "chat-output-volume"]) {
      if ($(id)) $(id).value = String(pct);
    }
    for (const id of ["output-volume-label", "chat-output-volume-label"]) {
      if ($(id)) $(id).textContent = pct + "%";
    }
  }

  async function loadAudioOutputs() {
    const sels = [$("output-select"), $("chat-output-select")].filter(Boolean);
    try {
      const [outs, st] = await Promise.all([
        invoke("list_audio_outputs"),
        invoke("get_audio_output_settings"),
      ]);
      audioOutId = (st && st.audio_output_id != null) ? st.audio_output_id : -1;
      audioOutVol = (st && typeof st.audio_output_volume === "number") ? st.audio_output_volume : 0.85;
      for (const sel of sels) {
        sel.innerHTML = "";
        let found = false;
        for (const o of outs) {
          const opt = document.createElement("option");
          opt.value = String(o.id);
          opt.textContent = o.name;
          if (o.id === audioOutId) found = true;
          sel.appendChild(opt);
        }
        if (!found) audioOutId = -1;
      }
      syncOutputUi();
      diag("OUTPUTS_LOADED count=" + outs.length + " selected=" + audioOutId + " volume=" + Math.round(audioOutVol * 100) + "%");
    } catch (e) {
      diag("OUTPUTS_ERR: " + e);
    }
  }

  async function saveAudioOutput(deviceId, volume) {
    try {
      const st = await invoke("set_audio_output_settings", {
        outputDeviceId: deviceId == null ? null : deviceId,
        volume: volume == null ? null : volume,
      });
      audioOutId = (st.audio_output_id != null) ? st.audio_output_id : -1;
      audioOutVol = st.audio_output_volume;
      syncOutputUi();
      diag("OUTPUT_SET id=" + audioOutId + " volume=" + Math.round(audioOutVol * 100) + "%");
    } catch (e) {
      showToast("Audio output save error: " + e);
    }
  }

  for (const id of ["output-select", "chat-output-select"]) {
    if ($(id)) $(id).addEventListener("change", () => {
      saveAudioOutput(parseInt($(id).value, 10), null).then(() => showToast("Audio output: " + $(id).options[$(id).selectedIndex].textContent));
    });
  }
  for (const id of ["output-volume", "chat-output-volume"]) {
    if ($(id)) {
      $(id).addEventListener("input", () => {
        audioOutVol = parseInt($(id).value, 10) / 100;
        syncOutputUi();
      });
      $(id).addEventListener("change", () => {
        saveAudioOutput(null, parseInt($(id).value, 10) / 100);
      });
    }
  }
  async function runOutputTest() {
    try {
      await invoke("stop_speaking");
      const res = await invoke("test_audio_output", { outputDeviceId: audioOutId, volume: audioOutVol });
      diag("OUTPUT_TEST opened=" + res.opened_device_id + " source=" + res.source);
      showToast("Playing test on selected output (" + Math.round(audioOutVol * 100) + "%)");
    } catch (e) {
      showToast("Audio test error: " + e);
    }
  }
  if ($("btn-test-output")) $("btn-test-output").addEventListener("click", runOutputTest);
  if ($("btn-chat-test-output")) $("btn-chat-test-output").addEventListener("click", runOutputTest);
  loadAudioOutputs();

  // --- Always-On Hands-Free Voice Sync ---
  let hfEnabled = true;
  function renderHandsFreeUi(st) {
    if (!st) return;
    hfEnabled = !!st.enabled;
    const btn = $("btn-handsfree-toggle");
    const lbl = $("hf-label");
    if (btn) {
      btn.classList.remove("hf-standby", "hf-listening", "hf-conversation", "hf-thinking", "hf-speaking", "hf-paused");
      btn.classList.add("hf-" + (st.mode || (hfEnabled ? "standby" : "paused")));
    }
    if (lbl) {
      lbl.textContent = hfEnabled ? ("Hands-Free: " + (st.label || ('Say "' + wakeWord + '"'))) : "Hands-Free: PAUSED";
    }
    if ($("telem-voice")) {
      $("telem-voice").textContent = hfEnabled ? String(st.mode || "standby").toUpperCase() : "PAUSED";
    }
  }

  async function initHandsFreeUi() {
    try {
      const st = await invoke("get_handsfree_status");
      renderHandsFreeUi(st);
    } catch (_) {}
    const ev = window.__TAURI__ && window.__TAURI__.event;
    if (ev && typeof ev.listen === "function") {
      ev.listen("handsfree-state", (e) => {
        renderHandsFreeUi(e.payload);
        if (e.payload && e.payload.mode === "speaking") setSpeakingUi(true);
        else if (e.payload && e.payload.mode !== "speaking") setSpeakingUi(false);
      });
      ev.listen("handsfree-level", (e) => {
        if (recording) return;
        const bar = $("mic-level-bar");
        if (bar) {
          const lvl = typeof e.payload === "number" ? e.payload : 0;
          const pct = Math.max(4, Math.min(100, Math.round(lvl * 420)));
          bar.style.width = pct + "%";
        }
      });
      ev.listen("handsfree-message", (e) => {
        if (streamRaf) { cancelAnimationFrame(streamRaf); streamRaf = 0; }
        streamBubble = null;
        streamBody = null;
        setStreamingUi(false);
        const reply = e.payload;
        if (reply && reply.messages) {
          lastReplySpeech = reply.speech || reply.text || "";
          renderMessages(reply.messages);
        }
      });
      bindStreamListeners();
    }
  }

  if ($("btn-handsfree-toggle")) {
    $("btn-handsfree-toggle").addEventListener("click", async () => {
      try {
        const st = await invoke("set_handsfree_enabled", { enabled: !hfEnabled });
        renderHandsFreeUi(st);
        showToast(st.enabled ? ('Hands-Free active — say "Hey ' + assistantName + '" anytime') : "Hands-Free paused");
      } catch (e) {
        showToast("Hands-Free toggle error: " + e);
      }
    });
  }
  initHandsFreeUi();

  // --- Thinking Toggle & Agent Hub (Memory, Skills, Scheduled Jobs) ---
  let thinkingEnabled = false;
  function renderThinkingUi(on) {
    thinkingEnabled = !!on;
    const btn = $("btn-thinking-toggle");
    if (btn) {
      btn.textContent = "Thinking: " + (thinkingEnabled ? "ON" : "OFF");
      btn.classList.toggle("pill-on", thinkingEnabled);
    }
  }
  if ($("btn-thinking-toggle")) {
    $("btn-thinking-toggle").addEventListener("click", async () => {
      try {
        const st = await invoke("set_thinking_enabled", { enabled: !thinkingEnabled });
        cachedLlmConfig = st.config;
        renderThinkingUi(!!(st.config && st.config.thinking_enabled));
        showToast(thinkingEnabled ? "Thinking mode enabled (deeper reasoning)" : "Thinking mode off (fastest voice & chat)");
      } catch (e) {
        showToast("Thinking toggle error: " + e);
      }
    });
  }

  document.querySelectorAll("[data-agent-tab]").forEach((btn) => {
    btn.addEventListener("click", () => openAgentTab(btn.dataset.agentTab));
  });

  function loadAgentHub() {
    loadMemories();
    loadSkills();
    loadJobs();
  }

  async function loadMemories() {
    const list = $("memory-list");
    if (!list) return;
    try {
      const q = ($("mem-search") && $("mem-search").value.trim()) || "";
      const items = q ? await invoke("memory_search", { query: q }) : await invoke("memory_list");
      list.innerHTML = "";
      if (!items.length) {
        list.innerHTML = '<div class="muted">No memories saved yet. Add one above or ask Barycenter to remember something in chat.</div>';
        return;
      }
      for (const m of items) {
        const row = document.createElement("div");
        row.className = "agent-item";
        const main = document.createElement("div");
        main.className = "agent-item-main";
        const badge = document.createElement("span");
        badge.className = "badge";
        badge.textContent = m.category;
        const text = document.createElement("div");
        text.style.marginTop = "4px";
        text.textContent = m.content;
        main.appendChild(badge);
        main.appendChild(text);

        const actions = document.createElement("div");
        actions.className = "agent-item-actions";
        const del = document.createElement("button");
        del.className = "ghost-btn";
        del.textContent = "Delete";
        del.addEventListener("click", async () => {
          try {
            await invoke("memory_delete", { id: m.id });
            loadMemories();
          } catch (e) { showToast("Delete error: " + e); }
        });
        actions.appendChild(del);
        row.appendChild(main);
        row.appendChild(actions);
        list.appendChild(row);
      }
    } catch (e) {
      list.innerHTML = '<div class="muted">Memory load error: ' + e + "</div>";
    }
  }

  if ($("btn-mem-add")) {
    $("btn-mem-add").addEventListener("click", async () => {
      const content = ($("mem-content") && $("mem-content").value.trim()) || "";
      const category = ($("mem-category") && $("mem-category").value) || "fact";
      if (!content) return;
      try {
        await invoke("memory_add", { category, content });
        $("mem-content").value = "";
        showToast("Memory saved");
        loadMemories();
      } catch (e) { showToast("Memory error: " + e); }
    });
  }
  if ($("btn-mem-refresh")) $("btn-mem-refresh").addEventListener("click", loadMemories);
  if ($("mem-search")) $("mem-search").addEventListener("input", loadMemories);

  let selectedSkillName = "";
  async function loadSkills() {
    const list = $("skills-list");
    if (!list) return;
    try {
      const items = await invoke("skills_list");
      list.innerHTML = "";
      if (!items.length) {
        list.innerHTML = '<div class="muted">No skills yet.</div>';
        return;
      }
      for (const s of items) {
        const row = document.createElement("div");
        row.className = "agent-item";
        row.style.cursor = "pointer";
        const main = document.createElement("div");
        main.className = "agent-item-main";
        const title = document.createElement("strong");
        title.textContent = s.name;
        const desc = document.createElement("div");
        desc.className = "muted";
        desc.style.fontSize = "12px";
        desc.style.marginTop = "2px";
        desc.textContent = s.description;
        main.appendChild(title);
        main.appendChild(desc);
        row.appendChild(main);
        row.addEventListener("click", () => openSkill(s.name));
        list.appendChild(row);
      }
    } catch (e) {
      list.innerHTML = '<div class="muted">Skills load error: ' + e + "</div>";
    }
  }

  async function openSkill(name) {
    try {
      const detail = await invoke("skills_get", { name });
      selectedSkillName = detail.name;
      if ($("skill-name")) $("skill-name").value = detail.name || "";
      if ($("skill-desc")) $("skill-desc").value = detail.description || "";
      if ($("skill-triggers")) $("skill-triggers").value = (detail.triggers || []).join(", ");
      if ($("skill-body")) $("skill-body").value = detail.body || "";
    } catch (e) { showToast("Open skill error: " + e); }
  }

  if ($("btn-skill-new")) {
    $("btn-skill-new").addEventListener("click", () => {
      selectedSkillName = "";
      if ($("skill-name")) $("skill-name").value = "";
      if ($("skill-desc")) $("skill-desc").value = "";
      if ($("skill-triggers")) $("skill-triggers").value = "";
      if ($("skill-body")) $("skill-body").value = "# Instructions\n";
    });
  }
  if ($("btn-skill-save")) {
    $("btn-skill-save").addEventListener("click", async () => {
      const name = ($("skill-name") && $("skill-name").value.trim()) || "";
      const description = ($("skill-desc") && $("skill-desc").value.trim()) || "";
      const triggers = (($("skill-triggers") && $("skill-triggers").value) || "")
        .split(",").map((s) => s.trim()).filter(Boolean);
      const body = ($("skill-body") && $("skill-body").value) || "";
      if (!name) return showToast("Enter a skill name first.");
      try {
        const saved = await invoke("skills_save", { name, description, triggers, body });
        selectedSkillName = saved.name;
        showToast("Saved skill: " + saved.name);
        loadSkills();
      } catch (e) { showToast("Save skill error: " + e); }
    });
  }
  if ($("btn-skill-delete")) {
    $("btn-skill-delete").addEventListener("click", async () => {
      const name = selectedSkillName || (($("skill-name") && $("skill-name").value.trim()) || "");
      if (!name) return;
      try {
        await invoke("skills_delete", { name });
        selectedSkillName = "";
        if ($("skill-name")) $("skill-name").value = "";
        if ($("skill-desc")) $("skill-desc").value = "";
        if ($("skill-triggers")) $("skill-triggers").value = "";
        if ($("skill-body")) $("skill-body").value = "";
        showToast("Deleted skill: " + name);
        loadSkills();
      } catch (e) { showToast("Delete skill error: " + e); }
    });
  }
  async function loadJobs() {
    const list = $("jobs-list");
    if (!list) return;
    try {
      const jobs = await invoke("jobs_list");
      list.innerHTML = "";
      if (!jobs.length) {
        list.innerHTML = '<div class="muted">No scheduled jobs yet. Create one above to run quiet background checks.</div>';
        return;
      }
      for (const j of jobs) {
        const row = document.createElement("div");
        row.className = "agent-item";
        const main = document.createElement("div");
        main.className = "agent-item-main";
        const title = document.createElement("strong");
        title.textContent = j.name + " · every " + j.interval_minutes + "m";
        const meta = document.createElement("div");
        meta.className = "muted";
        meta.style.fontSize = "12px";
        meta.style.marginTop = "2px";
        meta.textContent = (j.enabled ? "Enabled" : "Paused") + (j.last_status ? (" · last: " + j.last_status) : "");
        const prompt = document.createElement("div");
        prompt.style.fontSize = "12px";
        prompt.style.marginTop = "4px";
        prompt.textContent = j.prompt;
        main.appendChild(title);
        main.appendChild(meta);
        main.appendChild(prompt);
        if (j.last_output) {
          const out = document.createElement("div");
          out.className = "approval-card-details";
          out.textContent = j.last_output;
          main.appendChild(out);
        }

        const actions = document.createElement("div");
        actions.className = "agent-item-actions";
        const btnRun = document.createElement("button");
        btnRun.className = "primary-btn";
        btnRun.textContent = "Run Now";
        btnRun.addEventListener("click", async () => {
          btnRun.disabled = true;
          btnRun.textContent = "Running...";
          try {
            await invoke("jobs_run_now", { id: j.id });
            loadJobs();
          } catch (e) { showToast("Job run error: " + e); }
          finally { btnRun.disabled = false; btnRun.textContent = "Run Now"; }
        });
        const btnTog = document.createElement("button");
        btnTog.className = "ghost-btn";
        btnTog.textContent = j.enabled ? "Pause" : "Enable";
        btnTog.addEventListener("click", async () => {
          try {
            await invoke("jobs_toggle", { id: j.id, enabled: !j.enabled });
            loadJobs();
          } catch (e) { showToast("Toggle error: " + e); }
        });
        const btnDel = document.createElement("button");
        btnDel.className = "ghost-btn";
        btnDel.textContent = "Delete";
        btnDel.addEventListener("click", async () => {
          try {
            await invoke("jobs_delete", { id: j.id });
            loadJobs();
          } catch (e) { showToast("Delete error: " + e); }
        });
        actions.appendChild(btnRun);
        actions.appendChild(btnTog);
        actions.appendChild(btnDel);
        row.appendChild(main);
        row.appendChild(actions);
        list.appendChild(row);
      }
    } catch (e) {
      list.innerHTML = '<div class="muted">Jobs load error: ' + e + "</div>";
    }
  }

  if ($("btn-job-save")) {
    $("btn-job-save").addEventListener("click", async () => {
      const name = ($("job-name") && $("job-name").value.trim()) || "";
      const prompt = ($("job-prompt") && $("job-prompt").value.trim()) || "";
      const interval_minutes = Math.max(1, parseInt(($("job-interval") && $("job-interval").value) || "60", 10) || 60);
      const enabled = !!($("job-enabled") && $("job-enabled").checked);
      if (!name || !prompt) return showToast("Enter both job name and prompt.");
      try {
        await invoke("jobs_save", { job: { name, prompt, interval_minutes, enabled } });
        $("job-name").value = "";
        $("job-prompt").value = "";
        showToast("Scheduled job saved");
        loadJobs();
      } catch (e) { showToast("Save job error: " + e); }
    });
  }

  let selectedSubagentId = "";
  function renderSidebarCrew(items) {
    const box = $("sidebar-subagent-list");
    if (!box) return;
    box.innerHTML = "";
    if (!items || !items.length) {
      box.innerHTML = '<div class="muted" style="font-size:11px;padding:4px 8px;">No specialists yet</div>';
      return;
    }
    items.slice(0, 6).forEach((s) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "crew-chip";
      btn.innerHTML = '<span class="crew-dot"></span><span></span>';
      btn.querySelector("span:last-child").textContent = s.name || "Specialist";
      btn.addEventListener("click", () => {
        switchView("subagents");
        openSubagent(s.id);
      });
      box.appendChild(btn);
    });
  }

  async function loadSubagents() {
    const list = $("subagent-list");
    if (!list) return;
    try {
      const items = await invoke("list_subagents");
      renderSidebarCrew(items);
      list.innerHTML = "";
      if (!items.length) {
        list.innerHTML = '<div class="muted">No sub-agents yet. Create Research, Coding, Finance, or Gaming specialists.</div>';
        return;
      }
      for (const s of items) {
        const row = document.createElement("div");
        row.className = "agent-item orbit-sat";
        row.style.cursor = "pointer";
        const main = document.createElement("div");
        main.className = "agent-item-main";
        const title = document.createElement("strong");
        title.textContent = s.name;
        const desc = document.createElement("div");
        desc.className = "muted";
        desc.style.fontSize = "12px";
        desc.textContent = (s.role || "specialist") + " · " + s.memory_count + " memories";
        main.appendChild(title);
        main.appendChild(desc);
        row.appendChild(main);
        row.addEventListener("click", () => openSubagent(s.id));
        list.appendChild(row);
      }
    } catch (e) {
      list.innerHTML = '<div class="muted">Sub-agent load error: ' + e + "</div>";
    }
  }

  async function openSubagent(id) {
    try {
      const detail = await invoke("get_subagent", { id });
      selectedSubagentId = detail.id;
      if ($("subagent-name")) $("subagent-name").value = detail.name || "";
      if ($("subagent-role")) $("subagent-role").value = detail.role || "";
      if ($("subagent-model")) $("subagent-model").value = detail.model_override || "";
      if ($("subagent-instructions")) $("subagent-instructions").value = detail.instructions || "";
      if ($("subagent-desktop")) $("subagent-desktop").checked = !!detail.allow_desktop_control;
      if ($("subagent-chat-out")) {
        const lines = (detail.messages || []).map((m) => (m.role + ": " + m.content)).join("\n");
        $("subagent-chat-out").textContent = lines || "Replies appear here.";
      }
    } catch (e) { showToast("Open sub-agent error: " + e); }
  }

  if ($("btn-subagent-new")) {
    $("btn-subagent-new").addEventListener("click", () => {
      selectedSubagentId = "";
      if ($("subagent-name")) $("subagent-name").value = "";
      if ($("subagent-role")) $("subagent-role").value = "";
      if ($("subagent-model")) $("subagent-model").value = "";
      if ($("subagent-instructions")) $("subagent-instructions").value = "";
      if ($("subagent-desktop")) $("subagent-desktop").checked = false;
      if ($("subagent-chat-out")) $("subagent-chat-out").textContent = "Replies appear here.";
    });
  }
  if ($("btn-subagent-save")) {
    $("btn-subagent-save").addEventListener("click", async () => {
      const name = ($("subagent-name") && $("subagent-name").value.trim()) || "";
      if (!name) return showToast("Enter a sub-agent name first.");
      try {
        const saved = await invoke("save_subagent", {
          profile: {
            id: selectedSubagentId,
            name,
            role: ($("subagent-role") && $("subagent-role").value.trim()) || "",
            instructions: ($("subagent-instructions") && $("subagent-instructions").value.trim()) || "",
            model_override: ($("subagent-model") && $("subagent-model").value.trim()) || "",
            allow_desktop_control: !!($("subagent-desktop") && $("subagent-desktop").checked),
            messages: [],
            memories: [],
          },
        });
        selectedSubagentId = saved.id;
        showToast("Saved sub-agent: " + saved.name);
        loadSubagents();
      } catch (e) { showToast("Save sub-agent error: " + e); }
    });
  }
  if ($("btn-subagent-delete")) {
    $("btn-subagent-delete").addEventListener("click", async () => {
      if (!selectedSubagentId) return;
      try {
        await invoke("delete_subagent", { id: selectedSubagentId });
        selectedSubagentId = "";
        showToast("Sub-agent deleted");
        loadSubagents();
      } catch (e) { showToast("Delete sub-agent error: " + e); }
    });
  }
  if ($("btn-subagent-chat")) {
    $("btn-subagent-chat").addEventListener("click", async () => {
      if (!selectedSubagentId) return showToast("Save or select a sub-agent first.");
      const prompt = ($("subagent-chat-input") && $("subagent-chat-input").value.trim()) || "";
      if (!prompt) return;
      if ($("subagent-chat-out")) $("subagent-chat-out").textContent = "Working...";
      try {
        const reply = await invoke("chat_subagent", { id: selectedSubagentId, prompt });
        if ($("subagent-chat-out")) $("subagent-chat-out").textContent = reply;
        if ($("subagent-chat-input")) $("subagent-chat-input").value = "";
      } catch (e) {
        if ($("subagent-chat-out")) $("subagent-chat-out").textContent = "Sub-agent error: " + e;
      }
    });
  }


  // === Branching JSONL Sessions UI ===
  let sessionQueue = Promise.resolve();

  function queueSessionAction(action) {
    const result = sessionQueue.then(action, action);
    sessionQueue = result.catch(() => {});
    return result;
  }

  function messagesFromSessionState(st) {
    return (st.entries || [])
      .filter((e) => e.kind !== "branch_label" && e.kind !== "compaction")
      .map((e) => {
        const date = new Date(e.timestamp);
        const timestamp = Number.isNaN(date.getTime())
          ? ""
          : date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
        return { id: e.id, role: e.role, content: e.content, timestamp };
      });
  }

  async function renderSessionState(syncChat = false, fallbackState = null) {
    const st = await invoke("session_get_state");
    if (!st) return;
    const sessSel = $("session-select");
    if (sessSel) {
      sessSel.innerHTML = "";
      for (const s of (st.sessions || [])) {
        const opt = document.createElement("option");
        opt.value = s.id;
        opt.textContent = s.title || s.id;
        if (s.id === st.session_id) opt.selected = true;
        sessSel.appendChild(opt);
      }
      sessSel.value = st.session_id;
    }
    const brSel = $("branch-select");
    if (brSel) {
      brSel.innerHTML = "";
      for (const b of (st.branches || [])) {
        const opt = document.createElement("option");
        opt.value = b.name;
        opt.textContent = b.name + " (" + (b.message_count || 0) + ")";
        if (b.is_active) opt.selected = true;
        brSel.appendChild(opt);
      }
    }
    if (syncChat) {
      let msgs = null;
      let loadError = null;
      try {
        msgs = await invoke("get_messages");
      } catch (e) {
        loadError = e;
      }
      if (!Array.isArray(msgs) || msgs.length === 0) {
        let fallback = messagesFromSessionState(st);
        if (!fallback.length && fallbackState && fallbackState.session_id === st.session_id) {
          fallback = messagesFromSessionState(fallbackState);
        }
        if (fallback.length) msgs = fallback;
        else if (loadError) throw loadError;
      }
      renderMessages(msgs || []);
      diag("SESSION_RENDERED id=" + st.session_id + " messages=" + (msgs || []).length);
      if (typeof refreshHistory === "function") refreshHistory();
    }
  }

  function loadSessionState(syncChat = false) {
    return queueSessionAction(async () => {
      try {
        await renderSessionState(syncChat);
      } catch (e) {
        diag("SESSION_LOAD_ERROR");
        showToast("Load chat error: " + e);
      }
    });
  }

  function changeSession(command, args, errorLabel, successMessage = null) {
    return queueSessionAction(async () => {
      try {
        const st = await invoke(command, args);
        switchView("chat");
        await renderSessionState(true, st);
        if (successMessage) showToast(successMessage);
        return st;
      } catch (e) {
        showToast(errorLabel + ": " + e);
        try { await renderSessionState(false); } catch (_) {}
        return null;
      }
    });
  }

  function selectSession(sid) {
    if (!sid) return Promise.resolve(null);
    return changeSession("session_switch", { sessionId: sid }, "Switch session error");
  }

  async function forkFromMessage(entryId) {
    const st = await changeSession("session_fork", { entryId, branchName: null }, "Fork error");
    if (st) showToast("Forked new branch: " + (st.active_branch || "branch"));
  }

  if ($("session-select")) {
    $("session-select").addEventListener("change", () => {
      selectSession($("session-select").value);
    });
  }
  if ($("branch-select")) {
    $("branch-select").addEventListener("change", () => {
      const bname = $("branch-select").value;
      if (!bname) return;
      changeSession("session_switch_branch", { branchName: bname }, "Switch branch error", "Switched to branch: " + bname);
    });
  }
  for (const id of ["btn-session-new", "nav-new-chat"]) {
    if ($(id)) {
      $(id).addEventListener("click", () => {
        changeSession("session_new", { title: null }, "New session error", "Started fresh session");
      });
    }
  }
  if ($("btn-session-compact")) {
    $("btn-session-compact").addEventListener("click", () => {
      changeSession("session_compact", { keepRecent: 6 }, "Compact error", "Compacted active branch");
    });
  }

  // === Hot-Loadable Extensions UI ===
  async function loadExtensions() {
    const list = $("extensions-list");
    if (!list) return;
    try {
      const exts = await invoke("extensions_list") || [];
      if (!exts.length) {
        list.innerHTML = '<div class="muted" style="padding:10px;">No extensions yet. Create one above or ask Barycenter in chat to build a tool extension.</div>';
        return;
      }
      list.innerHTML = "";
      for (const ext of exts) {
        const card = document.createElement("div");
        card.className = "ext-card";
        const meta = document.createElement("div");
        meta.className = "ext-meta";
        meta.innerHTML =
          '<div><strong>' + escapeHtml(ext.name) + '</strong> <code style="font-size:11px;">ext:' + escapeHtml(ext.slug) + '</code> ' +
          '<span class="status-pill ' + (ext.enabled ? "enabled" : "") + '">' + (ext.enabled ? "enabled" : "disabled") + '</span> ' +
          '<span class="status-pill">' + escapeHtml(ext.kind) + '</span></div>' +
          '<div class="muted" style="font-size:12px;">' + escapeHtml(ext.description) + '</div>';
        const acts = document.createElement("div");
        acts.className = "ext-actions";

        const btnToggle = document.createElement("button");
        btnToggle.type = "button";
        btnToggle.className = "ghost-btn session-btn";
        btnToggle.textContent = ext.enabled ? "Disable" : "Enable";
        btnToggle.addEventListener("click", async () => {
          try {
            await invoke("extensions_toggle", { slug: ext.slug, enabled: !ext.enabled });
            loadExtensions();
          } catch (e) { showToast("Toggle error: " + e); }
        });

        const btnTest = document.createElement("button");
        btnTest.type = "button";
        btnTest.className = "ghost-btn session-btn";
        btnTest.textContent = "Test";
        btnTest.addEventListener("click", async () => {
          const outEl = $("ext-test-out");
          if (outEl) outEl.textContent = "Running ext:" + ext.slug + "...";
          try {
            const res = await invoke("extensions_test", { slug: ext.slug, args: {} });
            if (outEl) outEl.textContent = "ext:" + ext.slug + " => " + (res || "(empty output)");
          } catch (e) {
            if (outEl) outEl.textContent = "ext:" + ext.slug + " error: " + e;
          }
        });

        const btnDel = document.createElement("button");
        btnDel.type = "button";
        btnDel.className = "ghost-btn session-btn";
        btnDel.textContent = "Delete";
        btnDel.addEventListener("click", async () => {
          try {
            await invoke("extensions_delete", { slug: ext.slug });
            showToast("Deleted extension: " + ext.slug);
            loadExtensions();
          } catch (e) { showToast("Delete error: " + e); }
        });

        acts.appendChild(btnToggle);
        acts.appendChild(btnTest);
        acts.appendChild(btnDel);
        card.appendChild(meta);
        card.appendChild(acts);
        list.appendChild(card);
      }
    } catch (e) {
      list.innerHTML = '<div class="muted">Failed to load extensions: ' + escapeHtml(String(e)) + '</div>';
    }
  }

  if ($("btn-ext-refresh")) $("btn-ext-refresh").addEventListener("click", loadExtensions);
  if ($("btn-ext-save")) {
    $("btn-ext-save").addEventListener("click", async () => {
      const name = ($("ext-name") && $("ext-name").value.trim()) || "";
      const slug = ($("ext-slug") && $("ext-slug").value.trim().toLowerCase()) || "";
      const kind = ($("ext-kind") && $("ext-kind").value) || "command";
      const description = ($("ext-desc") && $("ext-desc").value.trim()) || "";
      const payload = ($("ext-payload") && $("ext-payload").value.trim()) || "";
      const timeout_secs = parseInt(($("ext-timeout") && $("ext-timeout").value) || "15", 10) || 15;
      if (!name || !slug || !description || !payload) {
        return showToast("Fill in name, slug, description, and command/URL/template.");
      }
      const input = {
        name,
        slug,
        description,
        enabled: true,
        kind,
        parameters: [],
        command: kind === "command" ? payload : null,
        script: null,
        script_ext: null,
        url: kind === "http_local" ? payload : null,
        method: kind === "http_local" ? "GET" : null,
        template: kind === "prompt_template" ? payload : null,
        timeout_secs,
        author: "user",
      };
      try {
        const saved = await invoke("extensions_save", { input });
        showToast("Hot-loaded extension: ext:" + saved.slug);
        if ($("ext-name")) $("ext-name").value = "";
        if ($("ext-slug")) $("ext-slug").value = "";
        if ($("ext-desc")) $("ext-desc").value = "";
        if ($("ext-payload")) $("ext-payload").value = "";
        loadExtensions();
      } catch (e) { showToast("Save extension error: " + e); }
    });
  }

  // === Durable Resumable Runs UI ===
  async function loadDurableRuns() {
    try {
      const [recoverable, all] = await Promise.all([
        invoke("durable_runs_recoverable"),
        invoke("durable_runs_list"),
      ]);
      const banner = $("durable-runs-banner");
      if (banner) {
        if (recoverable && recoverable.length > 0) {
          banner.style.display = "flex";
          banner.innerHTML = "";
          for (const r of recoverable.slice(0, 3)) {
            const row = document.createElement("div");
            row.className = "durable-banner-row";
            const info = document.createElement("div");
            const reasonHtml = r.pause_reason
              ? '<div class="muted" style="font-size:11.5px;margin-top:2px;">' + escapeHtml(r.pause_reason) + "</div>"
              : "";
            info.innerHTML =
              '<span class="status-pill ' + escapeHtml(r.status) + '">' + escapeHtml(r.status) + '</span> ' +
              '<strong>' + escapeHtml(r.goal) + '</strong> ' +
              '<span class="muted">(' + (r.steps ? r.steps.length : 0) + ' step(s))</span>' +
              reasonHtml;
            const acts = document.createElement("div");
            acts.className = "durable-banner-actions";
            const btnRes = document.createElement("button");
            btnRes.type = "button";
            btnRes.className = "primary-btn session-btn";
            btnRes.textContent = "Resume";
            btnRes.addEventListener("click", async () => {
              showToast("Resuming run " + r.run_id + "...");
              try {
                const reply = await invoke("durable_runs_resume", { runId: r.run_id });
                if (reply && reply.messages) renderMessages(reply.messages);
                await loadSessionState(false);
                await loadDurableRuns();
              } catch (e) { showToast("Resume error: " + e); }
            });
            const btnDis = document.createElement("button");
            btnDis.type = "button";
            btnDis.className = "ghost-btn session-btn";
            btnDis.textContent = "Dismiss";
            btnDis.addEventListener("click", async () => {
              try {
                await invoke("durable_runs_dismiss", { runId: r.run_id });
                await loadDurableRuns();
              } catch (e) { showToast("Dismiss error: " + e); }
            });
            acts.appendChild(btnRes);
            acts.appendChild(btnDis);
            row.appendChild(info);
            row.appendChild(acts);
            banner.appendChild(row);
          }
        } else {
          banner.style.display = "none";
          banner.innerHTML = "";
        }
      }

      const list = $("runs-list");
      if (list) {
        if (!all || !all.length) {
          list.innerHTML = '<div class="muted" style="padding:10px;">No durable runs recorded yet. Multi-step tool runs checkpoint automatically.</div>';
        } else {
          list.innerHTML = "";
          for (const r of all) {
            const card = document.createElement("div");
            card.className = "run-card";
            const meta = document.createElement("div");
            meta.className = "run-meta";
            meta.innerHTML =
              '<div><span class="status-pill ' + escapeHtml(r.status) + '">' + escapeHtml(r.status) + '</span> ' +
              '<strong>' + escapeHtml(r.goal) + '</strong></div>' +
              '<div class="muted" style="font-size:11.5px;">' + escapeHtml(r.run_id) + ' · ' + (r.steps ? r.steps.length : 0) + ' step(s)' +
              (r.next_step ? ' · Next: ' + escapeHtml(r.next_step) : '') + '</div>';
            const acts = document.createElement("div");
            acts.className = "run-actions";
            if (r.status === "interrupted" || r.status === "waiting") {
              const bRes = document.createElement("button");
              bRes.type = "button";
              bRes.className = "primary-btn session-btn";
              bRes.textContent = "Resume";
              bRes.addEventListener("click", async () => {
                switchView("chat");
                try {
                  const reply = await invoke("durable_runs_resume", { runId: r.run_id });
                  if (reply && reply.messages) renderMessages(reply.messages);
                  await loadSessionState(false);
                  await loadDurableRuns();
                } catch (e) { showToast("Resume error: " + e); }
              });
              acts.appendChild(bRes);
            }
            const bDel = document.createElement("button");
            bDel.type = "button";
            bDel.className = "ghost-btn session-btn";
            bDel.textContent = "Delete";
            bDel.addEventListener("click", async () => {
              try {
                await invoke("durable_runs_delete", { runId: r.run_id });
                loadDurableRuns();
              } catch (e) { showToast("Delete run error: " + e); }
            });
            acts.appendChild(bDel);
            card.appendChild(meta);
            card.appendChild(acts);
            list.appendChild(card);
          }
        }
      }
    } catch (_) {}
  }
  if ($("btn-runs-refresh")) $("btn-runs-refresh").addEventListener("click", loadDurableRuns);

  // Hook Agent Hub subtabs to refresh Extensions & Durable Runs when opened
  document.querySelectorAll("[data-agent-tab]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const tab = btn.getAttribute("data-agent-tab");
      if (tab === "extensions") loadExtensions();
      if (tab === "runs") loadDurableRuns();
    });
  });

  // === Scalable Desktop Barycenter Robot Settings ===
  function syncPetScaleUi(scale) {
    const pct = Math.round(Math.max(0.5, Math.min(2.0, Number(scale) || 1.0)) * 100);
    if ($("pet-scale-slider")) $("pet-scale-slider").value = String(pct);
    if ($("pet-scale-label")) $("pet-scale-label").textContent = pct + "%";
  }
  async function loadPetScale() {
    try {
      const s = await invoke("get_pet_scale");
      if (typeof s === "number") syncPetScaleUi(s);
    } catch (_) {}
  }
  if ($("pet-scale-slider")) {
    $("pet-scale-slider").addEventListener("input", () => {
      if ($("pet-scale-label")) $("pet-scale-label").textContent = $("pet-scale-slider").value + "%";
    });
    $("pet-scale-slider").addEventListener("change", async () => {
      const scale = Number($("pet-scale-slider").value) / 100;
      try {
        const applied = await invoke("set_pet_scale", { scale });
        syncPetScaleUi(applied);
        showToast("Barycenter size set to " + Math.round(applied * 100) + "%");
      } catch (e) { showToast("Scale error: " + e); }
    });
  }
  if ($("btn-pet-scale-reset")) {
    $("btn-pet-scale-reset").addEventListener("click", async () => {
      try {
        const applied = await invoke("set_pet_scale", { scale: 1.0 });
        syncPetScaleUi(applied);
        showToast("Barycenter size reset to 100%");
      } catch (e) { showToast("Reset scale error: " + e); }
    });
  }
  // === Audio Mode (Speaker Mode & Real-Time AEC) ===
  function syncAudioModeUi(cfg) {
    if (!cfg) return;
    if ($("speaker-mode-toggle")) $("speaker-mode-toggle").checked = !!cfg.speaker_mode;
    if ($("aec-enabled-toggle")) $("aec-enabled-toggle").checked = !!cfg.aec_enabled;
  }
  async function loadAudioMode() {
    try {
      const cfg = await invoke("get_audio_mode");
      syncAudioModeUi(cfg);
    } catch (_) {}
  }
  if ($("speaker-mode-toggle")) {
    $("speaker-mode-toggle").addEventListener("change", async () => {
      const speakerMode = $("speaker-mode-toggle").checked;
      try {
        const saved = await invoke("set_audio_mode", { speakerMode });
        syncAudioModeUi(saved);
        showToast(saved.speaker_mode ? "Speaker Mode ON (no self-interrupt)" : "Speaker Mode OFF (barge-in active)");
      } catch (e) { showToast("Audio mode error: " + e); }
    });
  }
  if ($("aec-enabled-toggle")) {
    $("aec-enabled-toggle").addEventListener("change", async () => {
      const aecEnabled = $("aec-enabled-toggle").checked;
      try {
        const saved = await invoke("set_audio_mode", { aecEnabled });
        syncAudioModeUi(saved);
        showToast(saved.aec_enabled ? "Echo Cancellation (AEC) ON" : "Echo Cancellation (AEC) OFF");
      } catch (e) { showToast("AEC toggle error: " + e); }
    });
  }

  if (window.__TAURI__ && window.__TAURI__.event && typeof window.__TAURI__.event.listen === "function") {
    window.__TAURI__.event.listen("pet-scale-changed", (e) => {
      if (e && typeof e.payload === "number") syncPetScaleUi(e.payload);
    });
    window.__TAURI__.event.listen("audio-mode-changed", (e) => {
      if (e && e.payload) syncAudioModeUi(e.payload);
    });
    window.__TAURI__.event.listen("chat-stream-done", () => {
      loadSessionState(false);
      loadDurableRuns();
    });
  }

  // Initial load for Pi patterns + Pet scale + Audio mode
  loadSessionState(false);
  loadExtensions();
  loadDurableRuns();
  loadPetScale();
  loadAudioMode();


  // === Conversation history panel, hidden chats, off-the-record ===
  const historyState = {
    open: false,
    query: "",
    view: null,
    expanded: new Set(),
    pendingHiddenAction: null,
    searchTimer: null,
  };

  function historyDate(iso) {
    const d = new Date(iso);
    return Number.isNaN(d.getTime()) ? null : d;
  }

  function historyGroupName(iso) {
    const d = historyDate(iso);
    if (!d) return "Earlier";
    const now = new Date();
    const startToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    if (d.getTime() >= startToday) return "Today";
    if (d.getTime() >= startToday - 86400000) return "Yesterday";
    return "Earlier";
  }

  function historyWhen(iso) {
    const d = historyDate(iso);
    if (!d) return "";
    const group = historyGroupName(iso);
    const time = d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
    if (group === "Today" || group === "Yesterday") return time;
    return d.toLocaleDateString([], { month: "short", day: "numeric" }) + ", " + time;
  }

  function branchWhen(iso) {
    const d = historyDate(iso);
    return d ? d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" }) : "";
  }

  async function refreshHistory() {
    try {
      const unlocked = !!(historyState.view && historyState.view.hidden_unlocked);
      historyState.view = await invoke("history_list", {
        query: historyState.query || null,
        includeHidden: unlocked || undefined,
      });
      // Keep hidden list if unlocked.
      if (historyState.view && historyState.view.hidden_unlocked && !unlocked) {
        historyState.view = await invoke("history_list", { query: historyState.query || null, includeHidden: true });
      }
      renderHistoryPanel();
      updatePrivacyIndicators();
    } catch (e) {
      const list = $("history-list");
      if (list) list.textContent = "Could not load conversations: " + e;
    }
  }

  function updatePrivacyIndicators() {
    const v = historyState.view;
    const badge = $("privacy-badge");
    const label = $("current-conversation-label");
    const offBtn = $("btn-offrecord");
    if (!v) return;
    if (badge) {
      if (v.privacy === "hidden") {
        badge.hidden = false;
        badge.className = "privacy-badge hidden-chat";
        badge.textContent = "\uD83D\uDD12 Hidden chat";
        badge.title = "This conversation is hidden: encrypted on disk and not shown in the normal list, search, memory, or saved runs.";
      } else if (v.privacy === "offrecord") {
        badge.hidden = false;
        badge.className = "privacy-badge offrecord";
        badge.textContent = "\uD83D\uDC41 Off-the-record";
        badge.title = "This temporary chat is never written to disk and disappears when closed.";
      } else {
        badge.hidden = true;
      }
    }
    if (offBtn) {
      offBtn.textContent = v.privacy === "offrecord" ? "Close off-the-record" : "Off-the-record";
    }
    if (label) {
      const all = (v.conversations || []).concat(v.hidden || []);
      const active = all.find((c) => c.is_active);
      if (v.privacy === "offrecord") label.textContent = "Temporary chat (not saved)";
      else if (active) {
        const multi = (active.branches || []).length > 1;
        const br = multi ? (active.branches.find((b) => b.is_active) || {}) : null;
        label.textContent = active.title + (br && br.name !== "main" ? " \u203A " + br.label : "");
      } else label.textContent = v.privacy === "normal" ? "New conversation" : "";
    }
  }

  function buildHistoryItem(c) {
    const item = document.createElement("div");
    item.className = "history-item" + (c.is_active ? " active" : "");
    const row = document.createElement("div");
    row.className = "history-row";
    const branches = Array.isArray(c.branches) ? c.branches : [];
    const multi = branches.length > 1;
    const key = (c.hidden ? "h:" : "n:") + c.id;
    const expand = document.createElement("button");
    expand.type = "button";
    expand.className = "history-expand" + (multi ? "" : " placeholder");
    const isOpen = historyState.expanded.has(key) || (c.is_active && multi);
    expand.textContent = isOpen ? "\u25BE" : "\u25B8";
    expand.title = multi ? "Show alternate versions (branches) of this conversation" : "";
    if (multi) {
      expand.addEventListener("click", (e) => {
        e.stopPropagation();
        if (historyState.expanded.has(key)) historyState.expanded.delete(key);
        else historyState.expanded.add(key);
        renderHistoryPanel();
      });
    }
    const open = document.createElement("button");
    open.type = "button";
    open.className = "history-open";
    const title = document.createElement("div");
    title.className = "history-title";
    title.textContent = c.title || "Untitled conversation";
    const meta = document.createElement("div");
    meta.className = "history-meta";
    const count = c.message_count || 0;
    meta.textContent = historyWhen(c.updated_at) + " \u00B7 " + count + (count === 1 ? " message" : " messages")
      + (multi ? " \u00B7 " + branches.length + " versions" : "");
    if (c.snippet) meta.textContent += " \u00B7 \u2026" + c.snippet;
    open.title = (c.title || "") + "\nLast updated " + (historyDate(c.updated_at) ? historyDate(c.updated_at).toLocaleString() : "");
    open.appendChild(title);
    open.appendChild(meta);
    open.addEventListener("click", () => openHistoryConversation(c.id, null, !!c.hidden));
    const actions = document.createElement("div");
    actions.className = "history-item-actions";
    const rename = document.createElement("button");
    rename.type = "button";
    rename.textContent = "Rename";
    rename.title = "Rename this conversation";
    rename.addEventListener("click", async (e) => {
      e.stopPropagation();
      const name = window.prompt("New name for this conversation:", c.title || "");
      if (name === null || !name.trim()) return;
      try {
        await invoke("history_rename", { sessionId: c.id, title: name.trim() });
        await refreshHistory();
      } catch (err) { showToast("Rename error: " + err); }
    });
    const del = document.createElement("button");
    del.type = "button";
    del.textContent = "Delete";
    del.title = "Delete this conversation permanently";
    del.addEventListener("click", async (e) => {
      e.stopPropagation();
      if (!window.confirm("Delete \"" + (c.title || "this conversation") + "\" permanently?")) return;
      try {
        await invoke("history_delete", { sessionId: c.id });
        await loadSessionState(true);
        await refreshHistory();
      } catch (err) { showToast("Delete error: " + err); }
    });
    actions.appendChild(rename);
    if (c.is_active && !c.hidden && (historyState.view || {}).privacy === "normal") {
      const hide = document.createElement("button");
      hide.type = "button";
      hide.textContent = "Hide";
      hide.title = "Move this conversation to Hidden (encrypted, PIN-locked)";
      hide.addEventListener("click", (e) => {
        e.stopPropagation();
        withHiddenUnlocked(async () => {
          try {
            await invoke("hidden_hide_current");
            await loadSessionState(true);
            await refreshHistory();
            showToast("Conversation moved to Hidden");
          } catch (err) { showToast("Hide error: " + err); }
        });
      });
      actions.appendChild(hide);
    }
    if (c.is_active && c.hidden) {
      const unhide = document.createElement("button");
      unhide.type = "button";
      unhide.textContent = "Unhide";
      unhide.title = "Move this hidden chat back to the normal list";
      unhide.addEventListener("click", async (e) => {
        e.stopPropagation();
        try {
          await invoke("hidden_unhide_current");
          await loadSessionState(true);
          await refreshHistory();
        } catch (err) { showToast("Unhide error: " + err); }
      });
      actions.appendChild(unhide);
    }
    actions.appendChild(del);
    row.appendChild(expand);
    row.appendChild(open);
    row.appendChild(actions);
    item.appendChild(row);
    if (multi && isOpen) {
      const wrap = document.createElement("div");
      wrap.className = "history-branches";
      for (const b of branches) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "history-branch" + (c.is_active && b.is_active ? " active" : "");
        let text = b.label || b.name;
        if (b.name !== "main" && b.started_at) {
          text = text.replace(/^Edited/, "Edited at " + branchWhen(b.started_at));
        }
        btn.textContent = (c.is_active && b.is_active ? "\u2713 " : "") + text + " (" + (b.message_count || 0) + ")";
        btn.title = b.name === "main"
          ? "The original version of this conversation"
          : "An alternate version created by forking from an earlier message";
        btn.addEventListener("click", () => openHistoryConversation(c.id, b.name, !!c.hidden));
        wrap.appendChild(btn);
      }
      item.appendChild(wrap);
    }
    return item;
  }

  function renderHistoryPanel() {
    const v = historyState.view;
    const list = $("history-list");
    if (!v || !list) return;
    list.textContent = "";
    const convs = v.conversations || [];
    if (!convs.length) {
      const empty = document.createElement("div");
      empty.className = "history-empty";
      empty.textContent = historyState.query ? "No conversations match your search." : "No saved conversations yet.";
      list.appendChild(empty);
    }
    let lastGroup = "";
    for (const c of convs) {
      const g = historyGroupName(c.updated_at);
      if (g !== lastGroup) {
        const label = document.createElement("div");
        label.className = "history-group-label";
        label.textContent = g;
        list.appendChild(label);
        lastGroup = g;
      }
      list.appendChild(buildHistoryItem(c));
    }
    const hiddenList = $("hidden-list");
    const lockBtn = $("btn-hidden-lock");
    const toggle = $("btn-hidden-toggle");
    if (hiddenList) {
      hiddenList.textContent = "";
      if (v.hidden_unlocked) {
        for (const c of (v.hidden || [])) hiddenList.appendChild(buildHistoryItem(c));
        if (!(v.hidden || []).length) {
          const empty = document.createElement("div");
          empty.className = "history-empty";
          empty.textContent = "No hidden chats yet.";
          hiddenList.appendChild(empty);
        }
      }
    }
    if (lockBtn) lockBtn.hidden = !v.hidden_unlocked;
    if (toggle) toggle.innerHTML = v.hidden_unlocked ? "\uD83D\uDD13 Hidden (unlocked)" : "\uD83D\uDD12 Hidden";
  }

  async function openHistoryConversation(id, branch, hidden) {
    if (chatBusy) return showToast("Wait for the current reply to finish, or stop it, before switching conversations.");
    try {
      await invoke("history_open", { sessionId: id, branch: branch || null, hidden: !!hidden });
      switchView("chat");
      await loadSessionState(true);
      await refreshHistory();
    } catch (e) {
      showToast("Open conversation error: " + e);
    }
  }

  function setHistoryOpen(open) {
    historyState.open = open;
    const panel = $("history-panel");
    if (panel) panel.hidden = !open;
    const btn = $("btn-history-toggle");
    if (btn) btn.setAttribute("aria-expanded", open ? "true" : "false");
    if (open) {
      refreshHistory();
      const s = $("history-search");
      if (s) setTimeout(() => s.focus(), 50);
    }
  }

  function showHiddenUnlock(action) {
    historyState.pendingHiddenAction = action || null;
    const form = $("hidden-unlock-form");
    if (!form) return;
    const pinSet = !historyState.view || historyState.view.pin_set;
    form.hidden = false;
    $("hidden-unlock-hint").textContent = pinSet
      ? "Enter your PIN or passphrase to open Hidden chats."
      : "First time: choose a PIN or passphrase (at least 4 characters) to protect Hidden chats.";
    $("hidden-pin-confirm").hidden = !!pinSet;
    $("btn-hidden-unlock").textContent = pinSet ? "Unlock" : "Set PIN & Unlock";
    $("hidden-unlock-error").textContent = "";
    $("hidden-pin-input").value = "";
    $("hidden-pin-confirm").value = "";
    setTimeout(() => $("hidden-pin-input").focus(), 50);
  }

  async function withHiddenUnlocked(action) {
    await refreshHistory();
    if (historyState.view && historyState.view.hidden_unlocked) return action();
    if (!historyState.open) setHistoryOpen(true);
    showHiddenUnlock(action);
  }

  async function submitHiddenUnlock() {
    const pin = $("hidden-pin-input").value;
    const pinSet = !historyState.view || historyState.view.pin_set;
    try {
      if (!pinSet) {
        if (pin !== $("hidden-pin-confirm").value) {
          $("hidden-unlock-error").textContent = "The two entries do not match.";
          return;
        }
        await invoke("hidden_set_pin", { pin });
      } else {
        await invoke("hidden_unlock", { pin });
      }
      $("hidden-pin-input").value = "";
      $("hidden-pin-confirm").value = "";
      $("hidden-unlock-form").hidden = true;
      await refreshHistory();
      const action = historyState.pendingHiddenAction;
      historyState.pendingHiddenAction = null;
      if (action) await action();
    } catch (e) {
      $("hidden-unlock-error").textContent = String(e);
    }
  }

  async function startOffRecord() {
    const v = historyState.view;
    try {
      if (v && v.privacy === "offrecord") {
        await invoke("private_leave");
        showToast("Off-the-record chat closed and discarded");
      } else {
        if (v && v.privacy === "hidden" && !window.confirm("Leave the hidden chat and start an off-the-record chat?")) return;
        await invoke("offrecord_start");
        showToast("Off-the-record: nothing in this chat is saved");
      }
      switchView("chat");
      await loadSessionState(true);
      await refreshHistory();
    } catch (e) { showToast("Off-the-record error: " + e); }
  }

  if ($("btn-history-toggle")) {
    $("btn-history-toggle").addEventListener("click", () => setHistoryOpen(!historyState.open));
    $("btn-history-close").addEventListener("click", () => setHistoryOpen(false));
    $("history-search").addEventListener("input", (e) => {
      historyState.query = e.target.value || "";
      clearTimeout(historyState.searchTimer);
      historyState.searchTimer = setTimeout(refreshHistory, 180);
    });
    $("btn-history-new").addEventListener("click", () => $("btn-session-new").click());
    $("btn-history-new-hidden").addEventListener("click", () => {
      withHiddenUnlocked(async () => {
        try {
          await invoke("hidden_new");
          switchView("chat");
          await loadSessionState(true);
          await refreshHistory();
        } catch (e) { showToast("Hidden chat error: " + e); }
      });
    });
    $("btn-history-offrecord").addEventListener("click", startOffRecord);
    $("btn-offrecord").addEventListener("click", startOffRecord);
    $("btn-hidden-toggle").addEventListener("click", () => {
      if (historyState.view && historyState.view.hidden_unlocked) return;
      showHiddenUnlock(null);
    });
    $("btn-hidden-unlock").addEventListener("click", submitHiddenUnlock);
    $("hidden-pin-input").addEventListener("keydown", (e) => {
      if (e.key === "Enter" && $("hidden-pin-confirm").hidden) submitHiddenUnlock();
    });
    $("hidden-pin-confirm").addEventListener("keydown", (e) => {
      if (e.key === "Enter") submitHiddenUnlock();
    });
    $("btn-hidden-cancel").addEventListener("click", () => {
      $("hidden-unlock-form").hidden = true;
      historyState.pendingHiddenAction = null;
    });
    $("btn-hidden-lock").addEventListener("click", async () => {
      try {
        await invoke("hidden_lock");
        $("hidden-unlock-form").hidden = true;
        await loadSessionState(true);
        await refreshHistory();
      } catch (e) { showToast("Lock error: " + e); }
    });
    $("btn-history-help").addEventListener("click", () => {
      const h = $("history-help");
      h.hidden = !h.hidden;
    });
    $("btn-history-help-close").addEventListener("click", () => { $("history-help").hidden = true; });
    if (window.__TAURI__ && window.__TAURI__.event) {
      window.__TAURI__.event.listen("privacy-locked", async () => {
        await loadSessionState(true);
        await refreshHistory();
      });
    }
    // Idle lock: after ~10 minutes without activity the backend locks Hidden;
    // poll so an open hidden chat leaves the screen promptly.
    let lastUiActivity = Date.now();
    ["mousemove", "keydown", "click"].forEach((ev) => document.addEventListener(ev, () => {
      if (Date.now() - lastUiActivity > 30000) invoke("hidden_touch").catch(() => {});
      lastUiActivity = Date.now();
    }, { passive: true }));
    setInterval(async () => {
      const v = historyState.view;
      if (!v || (v.privacy !== "hidden" && !v.hidden_unlocked)) return;
      try {
        const st = await invoke("privacy_status");
        if (!st.hidden_unlocked) {
          await loadSessionState(true);
          await refreshHistory();
        }
      } catch (_) {}
    }, 30000);
    refreshHistory();
  }

})();


// === Auto-continue long tasks ===
(function () {
  async function loadAutoContinuePref() {
    const el = $("tool-auto-continue-long-tasks");
    if (!el) return;
    try {
      const v = await invoke("get_ui_pref", { key: "auto_continue_long_tasks" });
      el.checked = v === null || v === undefined ? true : !!v;
    } catch (_) {
      el.checked = true;
    }
  }
  if ($("tool-auto-continue-long-tasks")) {
    $("tool-auto-continue-long-tasks").addEventListener("change", async (e) => {
      const enabled = !!e.target.checked;
      try {
        await invoke("set_ui_pref", { key: "auto_continue_long_tasks", value: enabled });
        showToast(enabled ? "Auto-continue long tasks enabled" : "Auto-continue long tasks disabled");
      } catch (err) {
        showToast("Auto-continue setting error: " + err);
      }
    });
    loadAutoContinuePref();
  }
})();

// === Task-complete laser show ===
(function () {
  async function loadLaserShowMode() {
    const sel = $("laser-show-mode");
    if (!sel) return;
    try {
      const m = await invoke("get_laser_show_mode");
      if (m === "off" || m === "pet" || m === "full") sel.value = m;
    } catch (_) {}
  }
  if ($("laser-show-mode")) {
    $("laser-show-mode").addEventListener("change", async () => {
      try {
        const m = await invoke("set_laser_show_mode", { mode: $("laser-show-mode").value });
        const label = m === "off" ? "Off" : m === "pet" ? "Pet only" : "Full screen";
        showToast("Task-complete laser show: " + label);
      } catch (e) { showToast("Laser show setting error: " + e); }
    });
    loadLaserShowMode();
  }
  if ($("btn-test-laser-show")) {
    $("btn-test-laser-show").addEventListener("click", async () => {
      try {
        await invoke("test_laser_show");
        showToast("Laser show test started");
      } catch (e) { showToast("Laser show test error: " + e); }
    });
  }
})();

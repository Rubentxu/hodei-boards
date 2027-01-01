// HDB-288 WebMCP bridge shim for the served Hodei Boards GUI.
//
// Behavior contract:
// - Feature detection only: tools are registered solely when the
//   browser exposes `navigator.modelContext` with a registration
//   method. Without WebMCP support this script is a silent no-op and
//   the usual GUI and keyboard experience is unchanged.
// - Same web principal: tool calls go to the same-origin bridge
//   (`/api/webmcp/*`) with the browser session's own credentials. No
//   credential is embedded in this file or in the served page; the
//   short-lived tool-session token is fetched at runtime over the
//   authenticated channel and kept in memory only.
// - Explicit consent per mutation: `create_task` and
//   `update_task_status` ask the user first (accessible dialog,
//   Escape cancels). Without consent no consent request and no
//   mutation request is sent, and the tool returns a visible error.
// - Immediate invalidation: when the server reports a stale session
//   (project/scope change or session close bumped the generation),
//   the shim drops its token, stops executing, and unregisters the
//   tools where the browser API offers unregistration.
// - The pinned bundle registers its own defensive tools (HDB-59)
//   through `navigator.modelContext.registerTool`. This shim loads
//   before the deferred bundle module and intercepts those managed
//   registrations, substituting the consent-gated bridge execution
//   so no mutation path bypasses consent. The interception is
//   verified by read-back identity after installation; if it cannot
//   be proven active the bridge fails closed: no tool session is
//   created, no bridge tool is registered, the registration surface
//   is neutralized where possible so the bundle offers no tool
//   mutations either, and the degraded state is published
//   (`window.__hodeiWebmcpState`, `data-hodei-webmcp` on <html> and
//   a visible badge) without breaking the habitual GUI.
// - Hosted deployments authenticate per request with an access
//   token the page never holds (the bundle sends no Authorization header and
//   no credential source exists in-page; inventing a second channel
//   is out of scope). When the bridge session is rejected with
//   401/403 the shim therefore stays explicitly disabled
//   (`degraded-unauthenticated` + badge) instead of inert silence.
(function () {
  "use strict";

  var MANAGED_TOOLS = ["create_task", "search_tasks", "board_cards", "history_tasks", "update_task_status"];
  var MUTATING_TOOLS = { create_task: true, update_task_status: true };
  var REVOKE_STORAGE_KEY = "hodei-webmcp-revoke-session";

  var sessionToken = null;
  var revoked = false;
  var modelContext = null;
  var originalRegisterTool = null;
  var originalRegisterTools = null;
  var intercepted = {};
  var registered = false;
  var interceptionVerified = false;
  var bridgeState = null;

  function supportedModelContext() {
    try {
      if (typeof navigator === "undefined") return null;
      var mc = navigator.modelContext;
      if (!mc) return null;
      if (
        typeof mc.registerTool !== "function" &&
        typeof mc.registerTools !== "function"
      ) {
        return null;
      }
      return mc;
    } catch (err) {
      return null;
    }
  }

  // Explicit bridge state, observable without breaking the GUI:
  // `unsupported` (no WebMCP in this browser), `active` (verified
  // interception + bridge session path available),
  // `degraded-interception` (registration surface could not be
  // proven consent-gated) and `degraded-unauthenticated` (hosted
  // deployment rejected the bridge session; see header). Degraded
  // states also render a small visible badge once a body exists.
  function publishState(state) {
    bridgeState = state;
    try {
      window.__hodeiWebmcpState = state;
    } catch (err) {}
    try {
      if (document.documentElement) {
        document.documentElement.setAttribute("data-hodei-webmcp", state);
      }
    } catch (err) {}
    if (state === "degraded-interception" || state === "degraded-unauthenticated") {
      showDegradedBadge(state);
    }
  }

  function showDegradedBadge(state) {
    var ensure = function () {
      try {
        if (document.querySelector('[data-testid="webmcp-degraded"]')) return;
        var badge = document.createElement("div");
        badge.setAttribute("data-testid", "webmcp-degraded");
        badge.setAttribute("role", "status");
        badge.textContent =
          state === "degraded-unauthenticated"
            ? "WebMCP tools are disabled: this deployment requires a sign-in the page cannot present."
            : "WebMCP tools are disabled: tool registration could not be verified.";
        badge.style.cssText =
          "position:fixed;left:12px;bottom:12px;z-index:9999;padding:8px 12px;" +
          "border-radius:8px;background:#111827;color:#fff;font:13px sans-serif";
        if (document.body) document.body.appendChild(badge);
      } catch (err) {}
    };
    try {
      if (typeof document !== "undefined" && document.body) {
        ensure();
      } else if (typeof document !== "undefined") {
        document.addEventListener("DOMContentLoaded", ensure, { once: true });
      }
    } catch (err) {}
  }

  function textResult(value, isError) {
    var payload = { content: [{ type: "text", text: typeof value === "string" ? value : JSON.stringify(value) }] };
    if (isError) payload.isError = true;
    return payload;
  }

  function errorText(response) {
    if (response && response.data && typeof response.data.error === "string") {
      return response.data.error;
    }
    return "request failed";
  }

  // Same route base as the bundle API client: in workspace mode a
  // project page lives under `/projects/{id}` and its API (and this
  // bridge) is nested there; recomputed per call so a client-side
  // project switch targets the new project's bridge, where the old
  // token is unknown and fails closed.
  function routeBase() {
    try {
      var path = (window.location && window.location.pathname) || "";
      var match = /^\/projects\/([^/]+)/.exec(path);
      return match ? "/projects/" + match[1] : "";
    } catch (err) {
      return "";
    }
  }

  function apiFetch(path, options) {
    var url = path.charAt(0) === "/" ? routeBase() + path : path;
    var init = {
      credentials: "same-origin",
      headers: { Accept: "application/json" },
    };
    if (options && options.method) init.method = options.method;
    if (options && options.body !== undefined) {
      init.headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(options.body);
    }
    if (options && options.keepalive) init.keepalive = true;
    return fetch(url, init).then(function (resp) {
      return resp
        .json()
        .catch(function () {
          return null;
        })
        .then(function (data) {
          return { ok: resp.ok, status: resp.status, data: data };
        });
    });
  }

  function isStaleCode(code) {
    return (
      code === "webmcp-session-stale" ||
      code === "webmcp-session-unknown" ||
      code === "webmcp-scope-mismatch" ||
      code === "webmcp-principal-mismatch" ||
      code === "webmcp-session-expired"
    );
  }

  function unregisterTools() {
    if (!modelContext) return;
    try {
      if (typeof modelContext.unregisterTool === "function") {
        MANAGED_TOOLS.forEach(function (name) {
          try {
            modelContext.unregisterTool(name);
          } catch (err) {}
        });
      } else if (typeof modelContext.unregisterTools === "function") {
        try {
          modelContext.unregisterTools(MANAGED_TOOLS);
        } catch (err) {}
      }
      // No disconnect(): revocation failing closed in the shim (and
      // server-side) is enough; tearing down the whole model
      // context could disturb registrations this page did not make.
    } catch (err) {}
  }

  function markRevoked() {
    revoked = true;
    sessionToken = null;
    registered = false;
    publishState("revoked");
    unregisterTools();
  }

  function revokeSession() {
    var token = sessionToken;
    markRevoked();
    if (token && typeof fetch === "function") {
      apiFetch("/api/webmcp/session/revoke", {
        method: "POST",
        body: { sessionToken: token },
        keepalive: true,
      }).catch(function () {});
    }
  }

  function summarize(tool, args) {
    try {
      if (tool === "create_task") {
        return "Create a task titled \"" + String((args && args.title) || "") + "\" in the current project.";
      }
      if (tool === "update_task_status") {
        return (
          "Change task " +
          String((args && args.id) || "") +
          " to status \"" +
          String((args && args.status) || "") +
          "\"."
        );
      }
      return "Run " + tool + ".";
    } catch (err) {
      return "Run " + tool + ".";
    }
  }

  function askConsent(tool, args) {
    return new Promise(function (resolve) {
      try {
        if (typeof document === "undefined" || !document.body) {
          resolve(false);
          return;
        }
        var overlay = document.createElement("div");
        overlay.setAttribute("role", "dialog");
        overlay.setAttribute("aria-modal", "true");
        overlay.setAttribute("aria-label", "Confirm WebMCP tool execution");
        overlay.setAttribute("data-testid", "webmcp-consent-dialog");

        var heading = document.createElement("p");
        heading.setAttribute("data-testid", "webmcp-consent-summary");
        heading.textContent =
          summarize(tool, args) + " Allow this tool to make the change?";
        overlay.appendChild(heading);

        var cancel = document.createElement("button");
        cancel.type = "button";
        cancel.textContent = "Cancel";
        cancel.setAttribute("data-testid", "webmcp-consent-cancel");

        var confirm = document.createElement("button");
        confirm.type = "button";
        confirm.textContent = "Confirm";
        confirm.setAttribute("data-testid", "webmcp-consent-confirm");

        var settled = false;
        function finish(value) {
          if (settled) return;
          settled = true;
          try {
            document.removeEventListener("keydown", onKey, true);
          } catch (err) {}
          try {
            overlay.remove();
          } catch (err) {}
          resolve(value);
        }
        function onKey(event) {
          if (event && event.key === "Escape") finish(false);
        }
        cancel.addEventListener("click", function () {
          finish(false);
        });
        confirm.addEventListener("click", function () {
          finish(true);
        });

        overlay.appendChild(cancel);
        overlay.appendChild(confirm);
        document.body.appendChild(overlay);
        document.addEventListener("keydown", onKey, true);
        if (typeof cancel.focus === "function") cancel.focus();
      } catch (err) {
        resolve(false);
      }
    });
  }

  function executeTool(tool, args) {
    return Promise.resolve()
      .then(function () {
        if (revoked || !sessionToken) {
          return {
            stale: true,
            result: textResult(
              "WebMCP tool unavailable: the tool session was closed or invalidated (project or session changed). Nothing was written.",
              true
            ),
          };
        }
        var callArgs = args && typeof args === "object" ? args : {};
        if (MUTATING_TOOLS[tool]) {
          return askConsent(tool, callArgs).then(function (consented) {
            if (!consented) {
              return {
                result: textResult(
                  "Not executed: user did not consent to " + tool + ". Nothing was written.",
                  true
                ),
              };
            }
            return apiFetch("/api/webmcp/consent", {
              method: "POST",
              body: { sessionToken: sessionToken, tool: tool, arguments: callArgs, consented: true },
            }).then(function (consentResp) {
              if (!consentResp.ok) {
                var code = consentResp.data && consentResp.data.code;
                if (isStaleCode(code)) markRevoked();
                return {
                  result: textResult(
                    "Not executed: consent could not be recorded (" + (consentResp.data && consentResp.data.error ? consentResp.data.error : "HTTP " + consentResp.status) + "). Nothing was written.",
                    true
                  ),
                };
              }
              return runExecute(tool, callArgs, consentResp.data && consentResp.data.consentId);
            });
          });
        }
        return runExecute(tool, callArgs, null);
      })
      .catch(function (err) {
        return {
          result: textResult(
            "WebMCP tool failed: " + (err && err.message ? err.message : String(err)),
            true
          ),
        };
      })
      .then(function (wrapped) {
        return wrapped.result;
      });
  }

  function runExecute(tool, callArgs, consentId) {
    var body = { sessionToken: sessionToken, tool: tool, arguments: callArgs };
    if (consentId) body.consentId = consentId;
    return apiFetch("/api/webmcp/execute", { method: "POST", body: body }).then(function (resp) {
      if (!resp.ok) {
        var code = resp.data && resp.data.code;
        if (isStaleCode(code)) markRevoked();
        return {
          result: textResult(
            "Tool " + tool + " failed (HTTP " + resp.status + "): " + errorText(resp) + ".",
            true
          ),
        };
      }
      return { result: textResult(resp.data) };
    });
  }

  function shimTool(descriptor) {
    var name = descriptor.name;
    return {
      name: name,
      description: descriptor.description,
      inputSchema: descriptor.inputSchema,
      execute: function (args) {
        return executeTool(name, args);
      },
    };
  }

  function registerShimTools(descriptors) {
    var tools = descriptors.filter(function (d) {
      return MANAGED_TOOLS.indexOf(d.name) !== -1;
    });
    if (typeof originalRegisterTool === "function") {
      tools.forEach(function (descriptor) {
        try {
          originalRegisterTool.call(modelContext, shimTool(descriptor));
        } catch (err) {}
      });
      registered = true;
      return;
    }
    if (typeof originalRegisterTools === "function") {
      try {
        originalRegisterTools.call(
          modelContext,
          tools.map(shimTool)
        );
        registered = true;
      } catch (err) {}
    }
  }

  function makeWrappers(mc) {
    var wrappers = {};
    if (originalRegisterTool) {
      wrappers.registerTool = function (tool) {
        try {
          if (tool && MANAGED_TOOLS.indexOf(tool.name) !== -1) {
            intercepted[tool.name] = tool;
            return;
          }
        } catch (err) {}
        return originalRegisterTool.call(mc, tool);
      };
    }
    if (originalRegisterTools) {
      wrappers.registerTools = function (tools) {
        var passthrough = [];
        (tools || []).forEach(function (tool) {
          if (tool && MANAGED_TOOLS.indexOf(tool.name) !== -1) {
            intercepted[tool.name] = tool;
          } else {
            passthrough.push(tool);
          }
        });
        if (passthrough.length > 0) {
          return originalRegisterTools.call(mc, passthrough);
        }
        return undefined;
      };
    }
    return wrappers;
  }

  // Read-back identity check: interception counts as active only
  // when every originally present registration method now reads
  // back as exactly the wrapper installed above. An assignment
  // that silently did not take effect (or threw under strict
  // mode) leaves the bundle's own tools able to mutate without
  // consent or generation checks, so it must never pass.
  function wrappersActive(mc, wrappers) {
    try {
      if (originalRegisterTool && mc.registerTool !== wrappers.registerTool) {
        return false;
      }
      if (originalRegisterTools && mc.registerTools !== wrappers.registerTools) {
        return false;
      }
      return !!(originalRegisterTool || originalRegisterTools);
    } catch (err) {
      return false;
    }
  }

  // Fail-closed last resort when no wrapper can be proven active:
  // hide the registration surface from the bundle (preferred) or
  // swallow registrations at the methods, so the page offers no
  // tool mutations at all. The habitual GUI is unaffected either
  // way; only the WebMCP tool surface disappears.
  function neutralizeSurface(mc) {
    try {
      Object.defineProperty(navigator, "modelContext", {
        value: undefined,
        writable: true,
        configurable: true,
      });
      if (navigator.modelContext === undefined) return;
    } catch (err) {}
    var swallow = function () {
      return undefined;
    };
    if (originalRegisterTool) {
      try {
        Object.defineProperty(mc, "registerTool", {
          value: swallow,
          writable: true,
          configurable: true,
        });
      } catch (err) {}
    }
    if (originalRegisterTools) {
      try {
        Object.defineProperty(mc, "registerTools", {
          value: swallow,
          writable: true,
          configurable: true,
        });
      } catch (err) {}
    }
  }

  function installInterception(mc) {
    modelContext = mc;
    originalRegisterTool =
      typeof mc.registerTool === "function" ? mc.registerTool : null;
    originalRegisterTools =
      typeof mc.registerTools === "function" ? mc.registerTools : null;
    var wrappers = makeWrappers(mc);

    if (wrappers.registerTool) {
      try {
        mc.registerTool = wrappers.registerTool;
      } catch (err) {}
    }
    if (wrappers.registerTools) {
      try {
        mc.registerTools = wrappers.registerTools;
      } catch (err) {}
    }
    if (wrappersActive(mc, wrappers)) {
      interceptionVerified = true;
      publishState("active");
      return true;
    }
    // Second attempt via defineProperty: covers surfaces that
    // reject plain assignment in strict mode (writable:false) but
    // still allow redefinition (configurable:true).
    if (wrappers.registerTool) {
      try {
        Object.defineProperty(mc, "registerTool", {
          value: wrappers.registerTool,
          writable: true,
          configurable: true,
        });
      } catch (err) {}
    }
    if (wrappers.registerTools) {
      try {
        Object.defineProperty(mc, "registerTools", {
          value: wrappers.registerTools,
          writable: true,
          configurable: true,
        });
      } catch (err) {}
    }
    if (wrappersActive(mc, wrappers)) {
      interceptionVerified = true;
      publishState("active");
      return true;
    }
    neutralizeSurface(mc);
    interceptionVerified = false;
    publishState("degraded-interception");
    return false;
  }

  function init() {
    try {
      var mc = supportedModelContext();
      if (!mc || typeof fetch !== "function") {
        if (!mc && bridgeState === null) publishState("unsupported");
        return;
      }
      if (!modelContext) installInterception(mc);
      if (!interceptionVerified) {
        // Fail closed (B1): without proven interception no tool
        // session is created and no bridge tool is registered, so
        // this page has no tool mutation path at all. The surface
        // was neutralized during install; the habitual GUI keeps
        // working exactly as before.
        publishState("degraded-interception");
        return;
      }
      apiFetch("/api/webmcp/session", { method: "POST", body: {} })
        .then(function (resp) {
          if (!resp.ok || !resp.data || typeof resp.data.sessionToken !== "string") {
            // Hosted guard rejection (401/403): the deployment
            // authenticates per request with a token this page
            // cannot present (no credential source exists in-page;
            // see header). Stay explicitly disabled and visible
            // instead of silently inert; register nothing either
            // way, and the GUI keeps working exactly as before.
            if (resp.status === 401 || resp.status === 403) {
              publishState("degraded-unauthenticated");
            }
            return null;
          }
          sessionToken = resp.data.sessionToken;
          revoked = false;
          var descriptors = [];
          if (Array.isArray(resp.data.tools)) {
            // Session response carries names only; schemas come from
            // the descriptors route below.
          }
          return apiFetch("/api/webmcp/tools", {}).then(function (toolsResp) {
            if (toolsResp.ok && toolsResp.data && Array.isArray(toolsResp.data.tools)) {
              descriptors = toolsResp.data.tools;
            }
            return descriptors;
          });
        })
        .then(function (descriptors) {
          if (revoked || !sessionToken) return;
          if (!descriptors || descriptors.length === 0) {
            // Descriptors route unreachable: fall back to the
            // schemas the bundle itself tried to register.
            descriptors = [];
            MANAGED_TOOLS.forEach(function (name) {
              if (intercepted[name]) descriptors.push(intercepted[name]);
            });
          }
          if (descriptors.length === 0) return;
          registerShimTools(descriptors);
        })
        .catch(function () {
          // Degrade silently: no WebMCP tools, GUI untouched.
        });
    } catch (err) {}
  }

  try {
    // Install the registration interception synchronously, before the
    // deferred application bundle registers its own tools.
    var bootContext = supportedModelContext();
    if (bootContext) {
      installInterception(bootContext);
    } else {
      publishState("unsupported");
    }

    if (typeof window !== "undefined") {
      window.__hodeiWebmcpRevoke = revokeSession;
      window.addEventListener("storage", function (event) {
        if (event && event.key === REVOKE_STORAGE_KEY) revokeSession();
      });
    }

    if (typeof document !== "undefined" && document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", init, { once: true });
    } else {
      init();
    }
  } catch (err) {
    // Silent degrade: a missing or broken WebMCP surface must never
    // break the GUI or its keyboard paths.
  }
})();

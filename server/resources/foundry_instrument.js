/*
Foundry instrumentation shim.
This file is injected into Foundry's app directory and monkey-patches express and socket.io to emit metrics
to the management server at /api/v1/manage/ingest.
Environment vars:
  FOUNDRY_MANAGEMENT_ENDPOINT - full URL (default: http://localhost:4445/api/v1/manage/ingest)
*/

(function () {
  try {
    const http = require("http");
    const origRequire = module.require;
    const managementUrl =
      process.env.FOUNDRY_MANAGEMENT_ENDPOINT ||
      `http://localhost:${process.env.SERVER_PORT ? parseInt(process.env.SERVER_PORT) + 1 : 4445}/api/v1/manage/ingest`;

    // Helper to POST JSON to management server (fire-and-forget)
    function postMetric(obj) {
      try {
        const data = JSON.stringify(obj);
        const url = new URL(managementUrl);
        const options = {
          hostname: url.hostname,
          port: url.port || 80,
          path: url.pathname,
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "Content-Length": Buffer.byteLength(data),
          },
        };
        const req = http.request(options);
        req.on("error", () => {});
        req.write(data);
        req.end();
      } catch (e) {}
    }

    // Monkey-patch express() factory so apps get metrics middleware
    try {
      const expressIdx = require.resolve("express");
      const express = require("express");
      if (express && express.application) {
        const origExpress = express;
        const origAppUse = express.application.use;
        const alreadyPatched = express.__foundry_instrument_patched;
        if (!alreadyPatched) {
          express.__foundry_instrument_patched = true;

          // Insert middleware at app creation by wrapping express()
          const origFactory = module.require.bind(module, "express");
          // We can't easily replace the module cache here safely across all cases,
          // so instead patch application.use to ensure our middleware is present once.
          express.application.use = function () {
            if (!this.__foundry_instrumented) {
              this.__foundry_instrumented = true;
              // metrics middleware
              this.use(function (req, res, next) {
                const start = Date.now();
                res.on("finish", function () {
                  const duration = Date.now() - start;
                  postMetric({
                    type: "http",
                    method: req.method,
                    path: req.path || req.url,
                    status: res.statusCode,
                    duration_ms: duration,
                  });
                });
                next();
              });
            }
            return origAppUse.apply(this, arguments);
          };
        }
      }
    } catch (e) {
      // express not available or failed to patch
    }

    // Monkey-patch socket.io to report connect/disconnect
    try {
      const sio = require("socket.io");
      const orig = sio;
      if (!sio.__foundry_instrument_socket_patched) {
        sio.__foundry_instrument_socket_patched = true;
        const Server = sio.Server || sio;
        const origOn = Server.prototype.on;
        Server.prototype.on = function (name, fn) {
          if (name === "connection") {
            const wrapped = function (socket) {
              postMetric({ type: "socket", event: "connect" });
              socket.on("disconnect", function () {
                postMetric({ type: "socket", event: "disconnect" });
              });
              return fn.call(this, socket);
            };
            return origOn.call(this, name, wrapped);
          }
          return origOn.call(this, name, fn);
        };
      }
    } catch (e) {
      // socket.io not present or failed
    }
  } catch (e) {}
})();

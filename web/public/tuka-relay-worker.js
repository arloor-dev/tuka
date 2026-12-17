importScripts("/tuka-wasm-exec.js");
const go = new Go();
const ready = WebAssembly.instantiateStreaming(fetch("/tuka-relay.wasm"), go.importObject)
  .then(({ instance }) => { go.run(instance); });
self.onmessage = async ({ data, ports: [port] }) => {
  try {
    await ready;
    self.relayRequest(data, port);
  } catch (error) {
    port.postMessage({ error: String(error) });
    port.close();
  }
};

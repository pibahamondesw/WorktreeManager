// scripts/ipc-protocol.js of tauri 2.10.2 for macOS and Windows, running only in the app's own main
// frame. Tauri runs every initialization script in every webview, and WebView2 in every frame, and
// this one holds the key that authorizes calls to the app. `window`, `window.top` and `location`
// can't be redefined, and no other script holds the key.
;(function () {
  if (window !== window.top) return
  if (`${location.protocol}//${location.host}` !== __APP_ORIGIN__) return

  const invokeKey = __INVOKE_KEY__
  let customProtocolIpcFailed = false

  function processIpcMessage(message) {
    if (
      message instanceof ArrayBuffer
      || ArrayBuffer.isView(message)
      || Array.isArray(message)
    ) {
      return { contentType: 'application/octet-stream', data: message }
    }
    const data = JSON.stringify(message, (_key, value) => {
      const SERIALIZE_TO_IPC_FN = '__TAURI_TO_IPC_KEY__'

      if (value instanceof Map) {
        return Object.fromEntries(value.entries())
      } else if (value instanceof Uint8Array) {
        return Array.from(value)
      } else if (value instanceof ArrayBuffer) {
        return Array.from(new Uint8Array(value))
      } else if (typeof value === 'object' && value !== null && SERIALIZE_TO_IPC_FN in value) {
        return value[SERIALIZE_TO_IPC_FN]()
      }
      return value
    })
    return { contentType: 'application/json', data }
  }

  function sendIpcMessage(message) {
    const { cmd, callback, error, payload, options } = message

    if (!customProtocolIpcFailed) {
      const { contentType, data } = processIpcMessage(payload)

      const headers = new Headers((options && options.headers) || {})
      headers.set('Content-Type', contentType)
      headers.set('Tauri-Callback', callback)
      headers.set('Tauri-Error', error)
      headers.set('Tauri-Invoke-Key', invokeKey)

      fetch(window.__TAURI_INTERNALS__.convertFileSrc(cmd, 'ipc'), {
        method: 'POST',
        body: data,
        headers
      })
        .then((response) => {
          const callbackId = response.headers.get('Tauri-Response') === 'ok' ? callback : error
          switch ((response.headers.get('content-type') || '').split(',')[0]) {
            case 'application/json':
              return response.json().then((r) => [callbackId, r])
            case 'text/plain':
              return response.text().then((r) => [callbackId, r])
            default:
              return response.arrayBuffer().then((r) => [callbackId, r])
          }
        })
        .then(
          ([callbackId, data]) => {
            window.__TAURI_INTERNALS__.runCallback(callbackId, data)
          },
          (e) => {
            console.warn(
              'IPC custom protocol failed, Tauri will now use the postMessage interface instead',
              e
            )
            customProtocolIpcFailed = true
            sendIpcMessage(message)
          }
        )
    } else {
      const { data } = processIpcMessage({
        cmd,
        callback,
        error,
        options: {
          ...options,
          customProtocolIpcBlocked: customProtocolIpcFailed
        },
        payload,
        __TAURI_INVOKE_KEY__: invokeKey
      })
      window.ipc.postMessage(data)
    }
  }

  Object.defineProperty(window.__TAURI_INTERNALS__, 'postMessage', {
    value: sendIpcMessage
  })
})()

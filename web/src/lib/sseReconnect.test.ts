import { describe, expect, test } from 'vite-plus/test'
import { startSseReconnect } from './sseReconnect'

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms))

// The Console Log view starts this once per visit and cancels it on unmount.
// A reconnect timer firing after cancel opens an SSE stream nobody aborts —
// one zombie authenticated connection per navigation (issue #2915).

// Mocked global fetch returning an immediately-done ReadableStream, per the
// issue's acceptance: the stream ends "normally", so a reconnect is scheduled.
function installDoneStreamFetch(): { calls: () => number; restore: () => void } {
  const realFetch = globalThis.fetch
  let calls = 0
  globalThis.fetch = (async () => {
    calls++
    return new Response(new ReadableStream<Uint8Array>({ start(c) { c.close() } }))
  }) as typeof fetch
  return { calls: () => calls, restore: () => (globalThis.fetch = realFetch) }
}

describe('startSseReconnect', () => {
  test('cancel during the first connect: fetch called exactly once', async () => {
    const mock = installDoneStreamFetch()
    try {
      // Real component shape: connect fetches and reads the done stream.
      const stop = startSseReconnect(async () => {
        const res = await globalThis.fetch('/api/translator/console-logs/stream')
        await res.body!.getReader().read()
      }, 5)
      stop()
      await sleep(60)
      expect(mock.calls()).toBe(1)
    } finally {
      mock.restore()
    }
  })

  test('cancel with a pending reconnect timer: no further connects', async () => {
    let calls = 0
    const stop = startSseReconnect(async () => {
      calls++
    }, 5)
    await sleep(30) // several cycles done; a reconnect timer is pending
    stop()
    const atCancel = calls
    await sleep(60)
    expect(calls).toBe(atCancel)
  })

  test('reconnects on schedule while still active', async () => {
    let calls = 0
    const stop = startSseReconnect(async () => {
      calls++
    }, 5)
    await sleep(30)
    stop()
    expect(calls).toBeGreaterThan(1)
  })

  test('cancel aborts the in-flight controller', async () => {
    let signal: AbortSignal | undefined
    let release = () => {}
    const gated = new Promise<void>((resolve) => {
      release = resolve
    })
    const stop = startSseReconnect(async (s) => {
      signal = s
      await gated
    }, 5)
    await sleep(1)
    stop()
    expect(signal?.aborted).toBe(true)
    release()
  })
})

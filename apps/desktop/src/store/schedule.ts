export const HIDDEN_FLUSH_MS = 250

export function frameOrTimeout(flush: () => void): void {
  let done = false
  let frame = 0
  let timer: ReturnType<typeof setTimeout> | undefined
  const run = () => {
    if (done) return
    done = true
    cancelAnimationFrame(frame)
    clearTimeout(timer)
    flush()
  }
  frame = requestAnimationFrame(run)
  timer = setTimeout(run, HIDDEN_FLUSH_MS)
}

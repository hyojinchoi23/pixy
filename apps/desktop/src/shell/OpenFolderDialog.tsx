import { useId, useState, type FormEvent } from "react"
import { Button } from "@/components/ui/button"
import { Dialog, DialogClose, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog"
import { Input } from "@/components/ui/input"
import { Label } from "@/components/ui/label"
import { FOCUS_RING } from "./rows"

export function OpenFolderDialog({
  open,
  onOpenChange,
  onCreate,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  onCreate: (cwd: string) => Promise<string | null>
}) {
  const [path, setPath] = useState("")
  const [pending, setPending] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const fieldId = useId()
  const errorId = useId()
  const cwd = path.trim()

  const change = (next: boolean) => {
    if (pending) return
    if (!next) {
      setPath("")
      setError(null)
    }
    onOpenChange(next)
  }

  const submit = async (event: FormEvent) => {
    event.preventDefault()
    if (cwd === "" || pending) return
    setPending(true)
    setError(null)
    const message = await onCreate(cwd)
    setPending(false)
    if (message !== null) {
      setError(message)
      return
    }
    setPath("")
    onOpenChange(false)
  }

  return (
    <Dialog open={open} onOpenChange={change}>
      <DialogContent>
        <form onSubmit={submit} aria-busy={pending || undefined} className="grid gap-4">
          <DialogHeader>
            <DialogTitle>Open folder</DialogTitle>
            <DialogDescription>Pixy starts a new session in this folder.</DialogDescription>
          </DialogHeader>
          <div className="grid gap-2">
            <Label htmlFor={fieldId}>Folder path</Label>
            <Input
              id={fieldId}
              value={path}
              onChange={(event) => setPath(event.target.value)}
              readOnly={pending}
              aria-invalid={error !== null || undefined}
              aria-describedby={error !== null ? errorId : undefined}
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
            />
            {error !== null && (
              <p id={errorId} role="alert" className="text-sm leading-5 text-destructive">
                {error}
              </p>
            )}
          </div>
          <DialogFooter>
            <DialogClose asChild>
              <Button type="button" variant="outline" disabled={pending} className={FOCUS_RING}>
                Cancel
              </Button>
            </DialogClose>
            <Button type="submit" disabled={pending || cwd === ""} aria-busy={pending || undefined} className={FOCUS_RING}>
              Start session
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}

import { useEffect, useState, type ComponentProps, type ReactNode } from "react"
import { Skeleton } from "@/components/ui/skeleton"
import { cn } from "@/lib/utils"

export const SKELETON_DELAY_MS = 200

export function LoadingSkeleton({
  loading,
  label,
  skeleton,
  className,
  children,
}: {
  loading: boolean
  label: string
  skeleton: ReactNode
  className?: string
  children: ReactNode
}) {
  const [shown, setShown] = useState(false)

  useEffect(() => {
    if (!loading) return
    const timer = window.setTimeout(() => setShown(true), SKELETON_DELAY_MS)
    return () => {
      window.clearTimeout(timer)
      setShown(false)
    }
  }, [loading])

  if (!loading) return children
  return (
    <div
      data-slot="loading-skeleton"
      role="status"
      aria-busy="true"
      aria-label={label}
      className={cn(className, !shown && "invisible")}
    >
      {skeleton}
    </div>
  )
}

export function SkeletonBlock(props: ComponentProps<typeof Skeleton>) {
  return <Skeleton aria-hidden="true" {...props} />
}

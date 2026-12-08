import { clsx, type ClassValue } from "clsx"
import { extendTailwindMerge } from "tailwind-merge"

// Pixy: teach tailwind-merge the elevation shadow names, so `shadow-raised` replaces a component's `shadow-xs`.
const twMerge = extendTailwindMerge({ extend: { theme: { shadow: ["raised"] } } })

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs))
}

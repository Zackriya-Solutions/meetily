'use client'

import { useEffect } from 'react'
import { RecordingWidget } from '@/components/RecordingWidget'

export default function WidgetPage() {
  // Same as the main window: no browser context menu in production.
  useEffect(() => {
    if (process.env.NODE_ENV !== 'production') return
    const block = (e: MouseEvent) => e.preventDefault()
    document.addEventListener('contextmenu', block)
    return () => document.removeEventListener('contextmenu', block)
  }, [])

  return <RecordingWidget />
}

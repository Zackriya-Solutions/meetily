import './globals.css'
import { Source_Sans_3 } from 'next/font/google'

const sourceSans3 = Source_Sans_3({
  subsets: ['latin'],
  weight: ['400', '500', '600', '700'],
  variable: '--font-source-sans-3',
})

/**
 * Minimal root shared by every window. The app shell and its providers live in
 * `(main)/layout.tsx`; the floating recording widget uses `(widget)/widget/layout.tsx`.
 */
export default function RootLayout({ children }: { children: React.ReactNode }) {
  return (
    <html lang="en">
      <body className={`${sourceSans3.variable} font-sans antialiased`}>{children}</body>
    </html>
  )
}

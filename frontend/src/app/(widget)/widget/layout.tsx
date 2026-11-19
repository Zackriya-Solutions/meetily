/**
 * Layout of the floating recording widget window: no app providers or toasts,
 * and a transparent page so only the rounded card shows over other apps.
 */
export default function WidgetLayout({ children }: { children: React.ReactNode }) {
  return (
    <>
      <style>{'html,body{background:transparent!important;overflow:hidden;}'}</style>
      {children}
    </>
  )
}

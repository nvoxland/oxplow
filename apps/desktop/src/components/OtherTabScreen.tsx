import type { ReactNode } from "react";

/** The whole window says the project is open in another tab of this
 *  browser: before this tab takes it over (`TakeOverGate`), and once
 *  another took it (`ReplacedScreen`). Its one action is Use it here. */
export function OtherTabScreen({ testId, onUseHere, children }: { testId: string; onUseHere(): void; children?: ReactNode }) {
  return (
    <div
      data-testid={`${testId}-screen`}
      role="alertdialog"
      aria-label="oxplow is open in another tab"
      style={{
        position: "fixed",
        inset: 0,
        zIndex: 10_000,
        background: "var(--bg-1)",
        color: "var(--fg)",
        display: "flex",
        flexDirection: "column",
        alignItems: "center",
        justifyContent: "center",
        gap: 12,
        padding: 24,
        textAlign: "center",
      }}
    >
      <div style={{ fontSize: "var(--text-lg)" }}>oxplow is open in another tab</div>
      <div style={{ color: "var(--text-muted)", maxWidth: 420 }}>
        This project is open in another tab or window of this browser. Only one of them can be used at a time.
      </div>
      {children}
      <button type="button" data-testid={`${testId}-use-here`} onClick={onUseHere} autoFocus>
        Use it here
      </button>
    </div>
  );
}

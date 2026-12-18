import { Icon } from "../icons";
import { useStore } from "../store";

export function Toasts() {
  const toasts = useStore((s) => s.toasts);
  const dismiss = useStore((s) => s.dismissToast);
  if (!toasts.length) return null;
  return (
    <div className="toasts" role="status" aria-live="polite">
      {toasts.map((toast) => (
        <div key={toast.id} className={`toast ${toast.level}`} onClick={() => dismiss(toast.id)}>
          <span className="ti">{toast.level === "error" ? <Icon.alert /> : <Icon.check />}</span>
          <span>{toast.text}</span>
        </div>
      ))}
    </div>
  );
}

import {
  useState,
  useEffect,
  useCallback,
  createContext,
  useContext,
  type ComponentType,
  type ReactNode,
  type SVGProps,
} from "react";
import {
  CheckCircleIcon,
  ExclamationCircleIcon,
  ExclamationTriangleIcon,
  InformationCircleIcon,
  XMarkIcon,
} from "@heroicons/react/24/outline";

type ToastType = "info" | "success" | "warning" | "error";

interface Toast {
  id: string;
  title: string;
  description?: string;
  type: ToastType;
}

interface ToasterContextValue {
  toasts: Toast[];
  addToast: (toast: Omit<Toast, "id">) => void;
  removeToast: (id: string) => void;
}

const ToasterContext = createContext<ToasterContextValue | undefined>(
  undefined,
);

function dismissAfter(type: ToastType): number {
  if (type === "error") return 5000;
  if (type === "warning") return 4000;
  return 2800;
}

export function ToasterProvider({ children }: { children: ReactNode }) {
  const [toasts, setToasts] = useState<Toast[]>([]);

  const addToast = useCallback((toast: Omit<Toast, "id">) => {
    const id = crypto.randomUUID();
    setToasts((prevToasts) => [...prevToasts.slice(-4), { id, ...toast }]);
  }, []);

  const removeToast = useCallback((id: string) => {
    setToasts((prevToasts) => prevToasts.filter((toast) => toast.id !== id));
  }, []);

  return (
    <ToasterContext.Provider value={{ toasts, addToast, removeToast }}>
      {children}
      <Toaster />
    </ToasterContext.Provider>
  );
}

export function useToast() {
  const context = useContext(ToasterContext);
  if (!context) {
    throw new Error("useToast must be used within a ToasterProvider");
  }
  return context;
}

const TOAST_STYLES: Record<
  ToastType,
  {
    border: string;
    iconBg: string;
    iconText: string;
    Icon: ComponentType<SVGProps<SVGSVGElement>>;
  }
> = {
  success: {
    border: "border-emerald-200/80",
    iconBg: "bg-emerald-50",
    iconText: "text-emerald-600",
    Icon: CheckCircleIcon,
  },
  error: {
    border: "border-rose-200/80",
    iconBg: "bg-rose-50",
    iconText: "text-rose-600",
    Icon: ExclamationCircleIcon,
  },
  warning: {
    border: "border-amber-200/80",
    iconBg: "bg-amber-50",
    iconText: "text-amber-600",
    Icon: ExclamationTriangleIcon,
  },
  info: {
    border: "border-[#ded8fb]",
    iconBg: "bg-[#f3f1ff]",
    iconText: "text-[#5b49ce]",
    Icon: InformationCircleIcon,
  },
};

function ToastItem({
  toast,
  onRemove,
}: {
  toast: Toast;
  onRemove: (id: string) => void;
}) {
  useEffect(() => {
    const timer = window.setTimeout(
      () => onRemove(toast.id),
      dismissAfter(toast.type),
    );
    return () => window.clearTimeout(timer);
  }, [onRemove, toast.id, toast.type]);

  const style = TOAST_STYLES[toast.type];
  const Icon = style.Icon;

  return (
    <div
      className={`animate-toast-in pointer-events-auto flex items-start gap-3 rounded-2xl border bg-white/95 p-3.5 shadow-lg shadow-slate-900/8 backdrop-blur-md ${style.border}`}
      role={toast.type === "error" ? "alert" : "status"}
    >
      <span
        className={`mt-0.5 grid h-7 w-7 shrink-0 place-items-center rounded-xl ${style.iconBg} ${style.iconText}`}
      >
        <Icon className="h-4 w-4" aria-hidden="true" />
      </span>
      <div className="min-w-0 flex-1 pt-0.5">
        <p className="text-sm font-medium leading-5 text-slate-900">
          {toast.title}
        </p>
        {toast.description && (
          <p className="mt-0.5 text-xs leading-5 text-slate-500">
            {toast.description}
          </p>
        )}
      </div>
      <button
        type="button"
        onClick={() => onRemove(toast.id)}
        className="grid h-7 w-7 shrink-0 place-items-center rounded-lg text-slate-400 transition-colors hover:bg-slate-100 hover:text-slate-600"
        aria-label="关闭提示"
      >
        <XMarkIcon className="h-4 w-4" aria-hidden="true" />
      </button>
    </div>
  );
}

export function Toaster() {
  const { toasts, removeToast } = useToast();

  if (toasts.length === 0) return null;

  return (
    <div className="pointer-events-none fixed top-20 right-3 left-3 z-50 flex flex-col gap-2.5 sm:left-auto sm:right-5 sm:w-96">
      {toasts.map((toast) => (
        <ToastItem key={toast.id} toast={toast} onRemove={removeToast} />
      ))}
    </div>
  );
}

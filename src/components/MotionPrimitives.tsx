import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
  type RefObject,
} from "react";

/**
 * 丝滑展开/收起容器：基于 CSS Grid `0fr <-> 1fr` 实现精准高度插值，
 * 支持中途反向打断，收起结束后自动卸载子节点避免残留焦点与无障碍干扰。
 */
interface CollapsibleProps {
  open: boolean;
  children: ReactNode;
  className?: string;
  innerClassName?: string;
  durationMs?: number;
}

export function Collapsible({
  open,
  children,
  className = "",
  innerClassName = "",
  durationMs = 240,
}: CollapsibleProps) {
  const [rendered, setRendered] = useState(open);
  const [expanded, setExpanded] = useState(open);

  useEffect(() => {
    if (open) {
      setRendered(true);
      let raf2 = 0;
      const raf1 = requestAnimationFrame(() => {
        raf2 = requestAnimationFrame(() => {
          setExpanded(true);
        });
      });
      return () => {
        cancelAnimationFrame(raf1);
        cancelAnimationFrame(raf2);
      };
    }

    setExpanded(false);
    const timer = setTimeout(() => {
      setRendered(false);
    }, durationMs);
    return () => clearTimeout(timer);
  }, [open, durationMs]);

  if (!rendered) {
    return null;
  }

  return (
    <div
      className={`tga-collapse ${className}`}
      data-open={expanded ? "true" : "false"}
      aria-hidden={!open || undefined}
    >
      <div
        className={`tga-collapse-inner ${innerClassName}`}
        style={{ pointerEvents: open ? "auto" : "none" }}
      >
        {children}
      </div>
    </div>
  );
}

/**
 * 带共享滑动指示块的分段控制器，适用于视图导航与外观主题切换。
 */
export interface SegmentOption<T extends string> {
  value: T;
  label: string;
}

interface SlidingSegmentedControlProps<T extends string> {
  options: ReadonlyArray<SegmentOption<T>>;
  value: T;
  onChange: (value: T) => void;
  ariaLabel: string;
  roleMode: "nav" | "radiogroup";
  buttonClassName?: string;
}

export function SlidingSegmentedControl<T extends string>({
  options,
  value,
  onChange,
  ariaLabel,
  roleMode,
  buttonClassName = "px-3 py-1",
}: SlidingSegmentedControlProps<T>) {
  const containerRef = useRef<HTMLDivElement>(null);
  const btnRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const [indicator, setIndicator] = useState<{
    left: number;
    width: number;
    ready: boolean;
  }>({ left: 0, width: 0, ready: false });

  const activeIndex = Math.max(
    0,
    options.findIndex((o) => o.value === value),
  );

  const measure = () => {
    const btn = btnRefs.current[activeIndex];
    if (!btn) {
      return;
    }
    const width = btn.offsetWidth;
    if (width <= 0) {
      return;
    }
    setIndicator({
      left: btn.offsetLeft,
      width,
      ready: true,
    });
  };

  useLayoutEffect(() => {
    measure();
    const container = containerRef.current;
    if (!container || typeof ResizeObserver === "undefined") {
      return;
    }
    const observer = new ResizeObserver(measure);
    observer.observe(container);
    return () => observer.disconnect();
  }, [activeIndex, options.length]);

  const handleRadioKeyDown = (
    event: KeyboardEvent<HTMLButtonElement>,
    idx: number,
  ) => {
    if (roleMode !== "radiogroup") {
      return;
    }
    if (event.key !== "ArrowRight" && event.key !== "ArrowLeft") {
      return;
    }
    event.preventDefault();
    const delta = event.key === "ArrowRight" ? 1 : -1;
    const nextIdx = (idx + delta + options.length) % options.length;
    onChange(options[nextIdx].value);
    btnRefs.current[nextIdx]?.focus();
  };

  const inner = (
    <div
      ref={containerRef}
      role={roleMode === "radiogroup" ? "radiogroup" : undefined}
      aria-label={roleMode === "radiogroup" ? ariaLabel : undefined}
      className="relative inline-flex items-center rounded-lg p-0.5 border"
      style={{
        backgroundColor: "var(--bg-content)",
        borderColor: "var(--border-hairline)",
      }}
    >
      <span
        aria-hidden="true"
        className="tga-segment-indicator"
        style={{
          transform: `translateX(${indicator.left}px)`,
          width: `${indicator.width}px`,
          opacity: indicator.ready ? 1 : 0,
        }}
      />
      {options.map((opt, idx) => {
        const active = opt.value === value;
        return (
          <button
            key={opt.value}
            ref={(el) => {
              btnRefs.current[idx] = el;
            }}
            type="button"
            role={roleMode === "radiogroup" ? "radio" : undefined}
            aria-checked={roleMode === "radiogroup" ? active : undefined}
            aria-current={roleMode === "nav" && active ? "page" : undefined}
            tabIndex={roleMode === "radiogroup" ? (active ? 0 : -1) : undefined}
            onClick={() => onChange(opt.value)}
            onKeyDown={(e) => handleRadioKeyDown(e, idx)}
            className={`relative z-10 rounded-md text-xs font-medium cursor-pointer transition-colors duration-150 ${buttonClassName}`}
            style={{
              backgroundColor:
                active && !indicator.ready ? "var(--bg-selected)" : "transparent",
              color: active ? "var(--accent-text)" : "var(--text-secondary)",
            }}
          >
            {opt.label}
          </button>
        );
      })}
    </div>
  );

  if (roleMode === "nav") {
    return <nav aria-label={ariaLabel}>{inner}</nav>;
  }
  return inner;
}

/**
 * 弹窗进出场过渡容器：进场轻柔磨砂+微缩放弹入，退场 130ms 淡出后安全卸载。
 */
interface ModalShellProps {
  open: boolean;
  onBackdropClose: () => void;
  dialogRef: RefObject<HTMLDivElement | null>;
  ariaLabel: string;
  maxWidthClass?: string;
  children: ReactNode;
}

export function ModalShell({
  open,
  onBackdropClose,
  dialogRef,
  ariaLabel,
  maxWidthClass = "max-w-md",
  children,
}: ModalShellProps) {
  const [rendered, setRendered] = useState(open);
  const [phase, setPhase] = useState<"entering" | "open" | "closing">(
    open ? "entering" : "closing",
  );

  useEffect(() => {
    if (open) {
      setRendered(true);
      setPhase("entering");
      let raf2 = 0;
      const raf1 = requestAnimationFrame(() => {
        raf2 = requestAnimationFrame(() => {
          setPhase("open");
        });
      });
      return () => {
        cancelAnimationFrame(raf1);
        cancelAnimationFrame(raf2);
      };
    }

    setPhase("closing");
    const timer = setTimeout(() => {
      setRendered(false);
    }, 140);
    return () => clearTimeout(timer);
  }, [open]);

  if (!rendered) {
    return null;
  }

  return (
    <div
      className="tga-modal-backdrop fixed inset-0 z-50 flex items-center justify-center p-4"
      data-state={phase === "open" ? "open" : "closed"}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) {
          onBackdropClose();
        }
      }}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={ariaLabel}
        data-state={phase}
        className={`tga-modal-panel w-full ${maxWidthClass} rounded-2xl border p-5 space-y-4`}
        style={{
          backgroundColor: "var(--bg-elevated)",
          borderColor: "var(--border-strong)",
          color: "var(--text-primary)",
        }}
      >
        {children}
      </div>
    </div>
  );
}

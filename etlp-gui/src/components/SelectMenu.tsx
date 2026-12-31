import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

import { isImeComposing } from "../keyboardLogic";
import {
    clampSelectHighlight,
    hasInertAncestor,
    resolveSelectDisplay,
} from "./selectMenuLogic";

export interface SelectOption<T extends string = string> {
    value: T;
    label: string;
    /** Optional dual-mode swatch preview (e.g. visual styles). */
    swatch?: [string, string];
}

interface SelectMenuProps<T extends string = string> {
    value: T;
    options: readonly SelectOption<T>[];
    onChange: (value: T) => void;
    disabled?: boolean;
    ariaLabel?: string;
    className?: string;
    minWidth?: number;
}

/**
 * Custom rounded popover dropdown replacing native OS `<select>` popups.
 * Uses a body portal with viewport auto-flip and full keyboard navigation.
 */
export function SelectMenu<T extends string = string>({
    value,
    options,
    onChange,
    disabled = false,
    ariaLabel,
    className,
    minWidth,
}: SelectMenuProps<T>) {
    const [open, setOpen] = useState(false);
    const [highlight, setHighlight] = useState(0);
    const [coords, setCoords] = useState<{
        left: number;
        top: number;
        width: number;
        maxHeight: number;
        above: boolean;
    } | null>(null);

    const triggerRef = useRef<HTMLButtonElement>(null);
    const listRef = useRef<HTMLDivElement>(null);
    const listId = useId();

    // An unknown value (hand-edited config, retired option) shows verbatim
    // instead of falsely presenting the first option as selected.
    const display = resolveSelectDisplay(value, options);
    const selectedIdx = display.selectedIdx;
    const current = selectedIdx >= 0 ? options[selectedIdx] : undefined;
    const highlightStart = selectedIdx >= 0 ? selectedIdx : 0;
    // Options shrinking under an open menu must not strand the
    // highlight past the end of the list (see selectMenuLogic).
    const activeHighlight = clampSelectHighlight(highlight, options.length);
    // A menu whose trigger was disabled (or whose options all
    // vanished) while open is closed for rendering and handlers
    // immediately; the reset below also clears the stored state
    // so re-enabling the trigger does not resurrect the popover.
    const isOpen = open && !disabled && options.length > 0;
    // Render-phase reset (not an effect): the stored state must
    // not resurrect the popover when the trigger re-enables.
    if (open && !isOpen) {
        setOpen(false);
        setCoords(null);
    }

    const close = () => {
        setOpen(false);
        setCoords(null);
    };

    const toggleOpen = () => {
        if (disabled || options.length === 0) return;
        // A modal inerted the trigger's subtree; the click that
        // still reaches here (focus was already inside, synthetic
        // dispatch) must not open the body-portal popover above it.
        if (hasInertAncestor(triggerRef.current)) {
            close();
            return;
        }
        if (open) {
            close();
        } else {
            setHighlight(highlightStart);
            setOpen(true);
        }
    };

    useLayoutEffect(() => {
        if (!isOpen) return;
        const measure = () => {
            const btn = triggerRef.current;
            if (!btn) return;
            const rect = btn.getBoundingClientRect();
            const margin = 10;
            const gap = 5;
            const spaceBelow = window.innerHeight - rect.bottom - margin;
            const spaceAbove = rect.top - margin;
            const estimatedH = Math.min(280, options.length * 32 + 10);
            const above =
                spaceBelow < Math.min(180, estimatedH) && spaceAbove > spaceBelow;
            const maxHeight = Math.max(
                120,
                Math.min(280, above ? spaceAbove - gap : spaceBelow - gap),
            );
            const menuWidth = Math.max(rect.width, minWidth ?? 168);
            const left = Math.max(
                margin,
                Math.min(rect.right - menuWidth, window.innerWidth - menuWidth - margin),
            );
            const top = above ? rect.top - gap : rect.bottom + gap;
            setCoords({ left, top, width: menuWidth, maxHeight, above });
        };
        measure();
        window.addEventListener("resize", measure);
        window.addEventListener("scroll", measure, true);
        return () => {
            window.removeEventListener("resize", measure);
            window.removeEventListener("scroll", measure, true);
        };
    }, [isOpen, options.length, minWidth]);

    useEffect(() => {
        if (!isOpen) return;
        const onPointerDown = (e: MouseEvent) => {
            // Mouse twin of the keydown guard below: the popover
            // portals to <body>, outside the subtree a modal
            // inerted, so inert does not reach the options — a
            // click on one would change the setting behind the
            // modal. Any pointerdown while inerted closes the
            // menu instead of picking.
            if (disabled || hasInertAncestor(triggerRef.current)) {
                close();
                return;
            }
            const target = e.target as Node | null;
            if (
                triggerRef.current?.contains(target) ||
                listRef.current?.contains(target)
            ) {
                return;
            }
            close();
        };
        const onKeyDown = (e: KeyboardEvent) => {
            // A modal opened over this menu inerted the trigger's
            // subtree, but the popover portals to <body> and this
            // handler is document-level, so keys meant for the
            // modal would still reach it: Enter would pick an
            // option behind the modal, Escape would be swallowed
            // before the modal sees it. Close and let the key
            // through untouched — no preventDefault, no onChange,
            // no focus steal back into the inert subtree.
            if (disabled || hasInertAncestor(triggerRef.current)) {
                close();
                return;
            }
            // IME composition (in a field beside/behind the menu):
            // Enter confirms the candidate, Escape cancels it,
            // arrows/space pick candidates — none of them may
            // pick, close, or move this menu's highlight.
            if (isImeComposing(e)) return;
            if (e.key === "Escape") {
                e.preventDefault();
                close();
                triggerRef.current?.focus();
            } else if (e.key === "ArrowDown") {
                e.preventDefault();
                setHighlight((activeHighlight + 1) % options.length);
            } else if (e.key === "ArrowUp") {
                e.preventDefault();
                setHighlight((activeHighlight - 1 + options.length) % options.length);
            } else if (e.key === "Home") {
                e.preventDefault();
                setHighlight(0);
            } else if (e.key === "End") {
                e.preventDefault();
                setHighlight(options.length - 1);
            } else if (e.key === "Enter" || e.key === " ") {
                e.preventDefault();
                const picked = options[activeHighlight];
                if (picked) onChange(picked.value);
                close();
                triggerRef.current?.focus();
            } else if (e.key === "Tab") {
                close();
            }
        };
        // Focus leaving for somewhere that is neither the trigger
        // nor the popover (a modal taking focus, a programmatic
        // move) ends the menu the same way: an open popover whose
        // keyboard owner moved on must not keep intercepting keys.
        // Focus landing on a popover option (click) stays inside.
        const onFocusIn = (e: FocusEvent) => {
            const target = e.target as Node | null;
            if (
                triggerRef.current?.contains(target) ||
                listRef.current?.contains(target)
            ) {
                return;
            }
            close();
        };
        document.addEventListener("mousedown", onPointerDown);
        document.addEventListener("keydown", onKeyDown);
        document.addEventListener("focusin", onFocusIn);
        return () => {
            document.removeEventListener("mousedown", onPointerDown);
            document.removeEventListener("keydown", onKeyDown);
            document.removeEventListener("focusin", onFocusIn);
        };
    }, [isOpen, activeHighlight, options, onChange, disabled]);

    useEffect(() => {
        if (!isOpen || !listRef.current) return;
        const el = listRef.current.children[activeHighlight] as HTMLElement | undefined;
        el?.scrollIntoView({ block: "nearest" });
    }, [isOpen, activeHighlight]);

    return (
        <>
            <button
                ref={triggerRef}
                type="button"
                role="combobox"
                className={`select-trigger${isOpen ? " open" : ""}${display.unknown ? " select-trigger-unknown" : ""}${className ? ` ${className}` : ""}`}
                title={display.unknown ? value : undefined}
                aria-haspopup="listbox"
                aria-expanded={isOpen}
                aria-controls={isOpen ? listId : undefined}
                aria-owns={isOpen ? listId : undefined}
                aria-activedescendant={
                    isOpen ? `${listId}-opt-${activeHighlight}` : undefined
                }
                aria-label={ariaLabel}
                disabled={disabled}
                onClick={toggleOpen}
                onKeyDown={(e) => {
                    // Focus can already sit here when a modal inerts
                    // the subtree; an inert trigger must not open.
                    if (disabled || hasInertAncestor(triggerRef.current)) return;
                    if (isImeComposing(e)) return;
                    if (
                        !isOpen &&
                        options.length > 0 &&
                        (e.key === "ArrowDown" || e.key === "ArrowUp")
                    ) {
                        e.preventDefault();
                        setHighlight(highlightStart);
                        setOpen(true);
                    }
                }}
            >
                <span className="select-trigger-val">
                    {current?.swatch && (
                        <span className="select-swatch" aria-hidden="true">
                            <span style={{ background: current.swatch[0] }} />
                            <span style={{ background: current.swatch[1] }} />
                        </span>
                    )}
                    <span className="select-trigger-label">{display.label}</span>
                </span>
                <svg
                    className="select-caret"
                    width="11"
                    height="11"
                    viewBox="0 0 12 12"
                    fill="none"
                    aria-hidden="true"
                >
                    <path
                        d="M3 4.5L6 7.5L9 4.5"
                        stroke="currentColor"
                        strokeWidth="1.4"
                        strokeLinecap="round"
                        strokeLinejoin="round"
                    />
                </svg>
            </button>
            {isOpen &&
                coords &&
                createPortal(
                    <div
                        ref={listRef}
                        id={listId}
                        role="listbox"
                        aria-label={ariaLabel}
                        className={`select-popover${coords.above ? " above" : ""}`}
                        style={{
                            left: coords.left,
                            top: coords.top,
                            width: coords.width,
                            maxHeight: coords.maxHeight,
                        }}
                        onMouseDown={(e) => {
                            // Inert popover surface (options bubble
                            // through here, padding/scrollbar land
                            // here directly): swallow the press so
                            // it cannot reach handlers behind the
                            // modal — an overlay click handler
                            // would close About / cancel Confirm
                            // for a press aimed at an option. The
                            // popover already dims under the modal
                            // backdrop (z-index below the modal
                            // base); this covers stacking contexts
                            // where it still receives the event.
                            if (disabled || hasInertAncestor(triggerRef.current)) {
                                e.stopPropagation();
                                close();
                            }
                        }}
                        onClick={(e) => {
                            if (disabled || hasInertAncestor(triggerRef.current)) {
                                e.stopPropagation();
                                close();
                            }
                        }}
                    >
                        {options.map((opt, idx) => {
                            const selected = opt.value === value;
                            const active = idx === activeHighlight;
                            return (
                                <button
                                    key={opt.value}
                                    id={`${listId}-opt-${idx}`}
                                    type="button"
                                    role="option"
                                    aria-selected={selected}
                                    className={`select-option${selected ? " selected" : ""}${active ? " active" : ""}`}
                                    onMouseEnter={() => {
                                        if (
                                            disabled ||
                                            hasInertAncestor(triggerRef.current)
                                        ) {
                                            close();
                                            return;
                                        }
                                        setHighlight(idx);
                                    }}
                                    onClick={(e) => {
                                        // Portal option behind a modal that
                                        // inerted the trigger: picking here
                                        // would change the setting behind
                                        // the modal (the keyboard channel
                                        // is guarded in the keydown handler;
                                        // this is its mouse twin). Close
                                        // without onChange or focus steal,
                                        // and stop the click here so it
                                        // cannot bubble on to an overlay
                                        // handler and dismiss the modal.
                                        if (
                                            disabled ||
                                            hasInertAncestor(triggerRef.current)
                                        ) {
                                            e.stopPropagation();
                                            close();
                                            return;
                                        }
                                        onChange(opt.value);
                                        close();
                                        triggerRef.current?.focus();
                                    }}
                                >
                                    <span className="select-opt-left">
                                        {opt.swatch && (
                                            <span
                                                className="select-swatch"
                                                aria-hidden="true"
                                            >
                                                <span
                                                    style={{ background: opt.swatch[0] }}
                                                />
                                                <span
                                                    style={{ background: opt.swatch[1] }}
                                                />
                                            </span>
                                        )}
                                        <span className="select-opt-label">
                                            {opt.label}
                                        </span>
                                    </span>
                                    {selected && (
                                        <svg
                                            className="select-check"
                                            width="12"
                                            height="12"
                                            viewBox="0 0 12 12"
                                            fill="none"
                                            aria-hidden="true"
                                        >
                                            <path
                                                d="M2.5 6.3L4.8 8.6L9.5 3.6"
                                                stroke="currentColor"
                                                strokeWidth="1.5"
                                                strokeLinecap="round"
                                                strokeLinejoin="round"
                                            />
                                        </svg>
                                    )}
                                </button>
                            );
                        })}
                    </div>,
                    document.body,
                )}
        </>
    );
}

export interface SegmentedOption<T extends string = string> {
    value: T;
    label: string;
}

/** Compact 2–3 option segmented control for short enumerations. */
export function SegmentedControl<T extends string = string>({
    value,
    options,
    onChange,
    disabled = false,
    ariaLabel,
}: {
    value: T;
    options: readonly SegmentedOption<T>[];
    onChange: (value: T) => void;
    disabled?: boolean;
    ariaLabel?: string;
}) {
    return (
        <div
            className={`seg-ctrl${disabled ? " disabled" : ""}`}
            role="radiogroup"
            aria-label={ariaLabel}
        >
            {options.map((opt) => {
                const active = opt.value === value;
                return (
                    <button
                        key={opt.value}
                        type="button"
                        role="radio"
                        aria-checked={active}
                        disabled={disabled}
                        className={`seg-btn${active ? " active" : ""}`}
                        onClick={() => {
                            if (!disabled && opt.value !== value) onChange(opt.value);
                        }}
                    >
                        {opt.label}
                    </button>
                );
            })}
        </div>
    );
}

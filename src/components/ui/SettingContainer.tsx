import React, { useEffect, useId, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Tooltip } from "./Tooltip";

interface SettingContainerProps {
  title: string;
  description: string;
  children: React.ReactNode;
  descriptionMode?: "inline" | "tooltip";
  /** With an inline description: more detail behind an info icon. */
  info?: string;
  /** Accessible name of the info icon (defaults to "More information"). */
  infoLabel?: string;
  grouped?: boolean;
  layout?: "horizontal" | "stacked";
  disabled?: boolean;
  tooltipPosition?: "top" | "bottom";
  className?: string;
}

interface InfoIconProps {
  text: string;
  label: string;
  position: "top" | "bottom";
}

/** An info icon that shows `text` on hover, click or Enter. */
const InfoIcon: React.FC<InfoIconProps> = ({ text, label, position }) => {
  const [showTooltip, setShowTooltip] = useState(false);
  const tooltipRef = useRef<HTMLDivElement>(null);
  const tooltipId = useId();

  // Handle click outside to close tooltip
  useEffect(() => {
    const handleClickOutside = (event: MouseEvent) => {
      if (
        tooltipRef.current &&
        !tooltipRef.current.contains(event.target as Node)
      ) {
        setShowTooltip(false);
      }
    };

    if (showTooltip) {
      document.addEventListener("mousedown", handleClickOutside);
      return () =>
        document.removeEventListener("mousedown", handleClickOutside);
    }
  }, [showTooltip]);

  const toggleTooltip = () => {
    setShowTooltip(!showTooltip);
  };

  // A click opens it: hovering has already opened it on a mouse, and a
  // toggle would close it under the pointer. A click outside closes it.
  return (
    <div
      ref={tooltipRef}
      className="relative"
      onMouseEnter={() => setShowTooltip(true)}
      onMouseLeave={() => setShowTooltip(false)}
      onClick={() => setShowTooltip(true)}
    >
      <svg
        className="w-4 h-4 text-mid-gray cursor-help hover:text-logo-primary transition-colors duration-200 select-none"
        fill="none"
        stroke="currentColor"
        viewBox="0 0 24 24"
        aria-label={label}
        aria-describedby={showTooltip ? tooltipId : undefined}
        role="button"
        tabIndex={0}
        onFocus={() => setShowTooltip(true)}
        onBlur={() => setShowTooltip(false)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            toggleTooltip();
          } else if (e.key === "Escape") {
            setShowTooltip(false);
          }
        }}
      >
        <path
          strokeLinecap="round"
          strokeLinejoin="round"
          strokeWidth={2}
          d="M13 16h-1v-4h-1m1-4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z"
        />
      </svg>
      {showTooltip && (
        <Tooltip targetRef={tooltipRef} position={position}>
          <p
            id={tooltipId}
            role="tooltip"
            className="text-sm text-center leading-relaxed"
          >
            {text}
          </p>
        </Tooltip>
      )}
    </div>
  );
};

export const SettingContainer: React.FC<SettingContainerProps> = ({
  title,
  description,
  children,
  descriptionMode = "tooltip",
  info,
  infoLabel,
  grouped = false,
  layout = "horizontal",
  disabled = false,
  tooltipPosition = "top",
  className,
}) => {
  const { t } = useTranslation();
  const tooltipMode = descriptionMode === "tooltip";
  // In tooltip mode the icon carries the description. Inline, it carries
  // the extra `info`, when there is one.
  const iconText = tooltipMode ? description : info;
  const position = layout === "stacked" ? "top" : tooltipPosition;

  const heading = (
    <div className="flex items-center gap-2">
      <h3 className={`text-sm font-medium ${disabled ? "opacity-50" : ""}`}>
        {title}
      </h3>
      {iconText && (
        <InfoIcon
          text={iconText}
          label={(!tooltipMode && infoLabel) || t("common.moreInfo")}
          position={position}
        />
      )}
    </div>
  );
  const inlineDescription = !tooltipMode && (
    <p className={`text-sm ${disabled ? "opacity-50" : ""}`}>{description}</p>
  );

  const containerClasses = grouped
    ? "px-4 p-2"
    : "px-4 p-2 rounded-lg border border-mid-gray/20";

  if (layout === "stacked") {
    return (
      <div className={containerClasses}>
        <div className="mb-2">
          {heading}
          {inlineDescription}
        </div>
        <div className="w-full">{children}</div>
      </div>
    );
  }

  // Horizontal layout (default)
  const horizontalContainerClasses = [
    grouped
      ? "flex items-center justify-between px-4 p-2"
      : "flex items-center justify-between px-4 p-2 rounded-lg border border-mid-gray/20",
    className,
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <div className={horizontalContainerClasses}>
      <div className="max-w-2/3">
        {heading}
        {inlineDescription}
      </div>
      <div className="relative">{children}</div>
    </div>
  );
};

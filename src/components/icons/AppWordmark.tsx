import React from "react";

// The fazer.ai reader logo is not drawn yet, so the app shows the name as
// text, like the product page does. The brand is always lowercase.
const APP_NAME = "fazer.ai reader";

const AppWordmark = ({
  size = "md",
  className = "",
}: {
  size?: "md" | "lg";
  className?: string;
}) => (
  <span
    className={`block font-semibold tracking-tight text-text whitespace-nowrap ${
      size === "lg" ? "text-3xl" : "text-lg"
    } ${className}`}
  >
    {APP_NAME}
  </span>
);

export default AppWordmark;

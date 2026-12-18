import React from "react";
import { createRoot } from "react-dom/client";

import { App } from "./App";
import { applyTheme, useStore } from "./store";
import "./styles.css";

applyTheme(useStore.getState().theme, useStore.getState().accent);
useStore.getState().boot();

createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);

import { mount } from "svelte";
import "./app.css";
import App from "./App.svelte";
import { applyCachedScheme } from "./lib/schemes";

applyCachedScheme();

// Focus rings only while the keyboard moves focus (app.css): a click turns
// them off, Tab, arrows or F6 back on.
const root = document.documentElement;
addEventListener("pointerdown", () => (root.dataset.input = "pointer"), true);
addEventListener(
  "keydown",
  (e) => {
    if (e.key === "Tab" || e.key === "F6" || e.key.startsWith("Arrow")) root.dataset.input = "keys";
  },
  true,
);

// The webview's own right-click menu (Reload, Back, Inspect Element) is for
// web pages, not this app. Keep it in text fields and on selected text, for
// Cut, Copy and Paste, and everywhere in development builds, for the
// inspector.
if (!import.meta.env.DEV) {
  addEventListener("contextmenu", (e) => {
    const t = e.target as HTMLElement | null;
    const editable = t?.closest("input, textarea, [contenteditable]:not([contenteditable='false'])");
    const selected = !!getSelection()?.toString();
    if (!editable && !selected) e.preventDefault();
  });
}

export default mount(App, { target: document.getElementById("app")! });

import "./fonts/fonts.css";
import "./app.css";
import { mount } from "svelte";
import App from "./App.svelte";
import { initI18n } from "./i18n/index.svelte";

// The chosen language's pack first, so the first draw is already in it.
void initI18n().finally(() => mount(App, { target: document.getElementById("app")! }));

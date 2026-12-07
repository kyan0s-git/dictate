import { mount } from "svelte";
import "@fontsource-variable/fraunces/opsz.css";
import "@fontsource-variable/instrument-sans/index.css";
import "@fontsource-variable/source-serif-4/opsz.css";
import "./lib/theme.svelte";
import "./app.css";
import App from "./App.svelte";

const target = document.getElementById("app");
if (!target) throw new Error("missing #app");
export default mount(App, { target });

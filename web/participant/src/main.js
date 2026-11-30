import { mount } from 'svelte'

import './styles.css'
import App from './App.svelte'

// One mount, at the element `index.html` declares. There is no server-rendered markup to
// hydrate: the app is a static tree behind a cookie, and a signed-out visitor sees the same
// shell the HTML gives them until the session is read.
export default mount(App, { target: document.getElementById('app') })

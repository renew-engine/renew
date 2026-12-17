## This project

An interface over a 3D scene: a panel with a title, a speed readout and three buttons that change
how fast the cube turns. The UI plugin owns the interface (`UiLayer`); the game builds the tree once
in `GameUi::new`, reads click events in `update`, and queues commands that the fixed-step
simulation applies on the next tick (so a recorded session replays to the same digest).

- `src/main.rs`, module `sim`: the turntable (integers only, `digest()`).
- `GameUi`: interface wiring, the scene (`render`).
- Capture and headless runs press "Faster" once a second by themselves.

Useful engine crates for this project: `renew-ui` (the widget kit: panels, labels, buttons,
checkboxes, sliders, text fields, lists, styling, focus and controller navigation), `renew-canvas`
(2D drawing under the interface), `renew-render`, `renew-font`.

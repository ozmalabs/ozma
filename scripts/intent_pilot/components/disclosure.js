(function (global) {
  "use strict";

  let nextId = 0;

  function makeId() {
    nextId += 1;
    return "ozma-disclosure-" + String(nextId);
  }

  function create(root, onChange) {
    let open = false;
    const id = makeId();

    const wrapper = document.createElement("div");
    wrapper.className = "ozma-disclosure";

    const button = document.createElement("button");
    button.type = "button";
    button.className = "ozma-disclosure-toggle";
    button.id = id + "-button";
    button.textContent = "Toggle details";
    button.setAttribute("aria-controls", id + "-panel");

    const panel = document.createElement("div");
    panel.className = "ozma-disclosure-panel";
    panel.id = id + "-panel";
    panel.setAttribute("role", "region");
    panel.setAttribute("aria-labelledby", button.id);
    panel.textContent = "Disclosure panel content";

    wrapper.append(button, panel);
    root.replaceChildren(wrapper);

    function paint() {
      if (open) {
        button.setAttribute("aria-expanded", "true");
        panel.hidden = false;
        wrapper.dataset.open = "true";
      } else {
        button.setAttribute("aria-expanded", "false");
        panel.hidden = true;
        wrapper.dataset.open = "false";
      }
    }

    function notify() {
      if (typeof onChange === "function") {
        onChange(open);
      }
    }

    function setOpen(value) {
      const next = Boolean(value);
      if (next === open) {
        return false;
      }
      open = next;
      paint();
      notify();
      return true;
    }

    function toggle() {
      setOpen(!open);
    }

    function isOpen() {
      return open;
    }

    function onButtonClick() {
      toggle();
    }

    button.addEventListener("click", onButtonClick);
    paint();
    return { toggle: toggle, isOpen: isOpen };
  }

  global.OzmaDisclosure = { create: create };
})(window);

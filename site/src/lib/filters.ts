export function enhanceFilters(fields: HTMLSelectElement[]) {
  if (typeof HTMLElement.prototype.showPopover !== "function") return;

  const triggers = fields.map((field) => {
    const trigger = document.createElement("button");
    const menu = document.createElement("div");
    const name = field.getAttribute("aria-label")!;
    menu.className = "choices";
    menu.id = field.id + "-options";
    menu.popover = "auto";
    menu.setAttribute("role", "listbox");
    menu.setAttribute("aria-label", name);
    trigger.className = "trigger";
    trigger.setAttribute("aria-haspopup", "listbox");
    trigger.setAttribute("aria-controls", menu.id);
    trigger.setAttribute("aria-expanded", "false");
    field.hidden = true;
    field.after(trigger, menu);

    function open() {
      const options = Array.from(field.options).filter((o) => !o.disabled);
      const buttons = options.map((option) => {
        const item = document.createElement("button");
        item.textContent = option.text;
        item.tabIndex = -1;
        item.setAttribute("role", "option");
        item.setAttribute("aria-selected", String(option.selected));
        item.onclick = () => {
          field.value = option.value;
          field.dispatchEvent(new Event("change"));
          sync();
          menu.hidePopover();
          trigger.focus();
        };
        return item;
      });
      menu.replaceChildren(...buttons);
      const rect = trigger.getBoundingClientRect();
      menu.style.minWidth = rect.width + "px";
      menu.showPopover();
      const below = innerHeight - rect.bottom;
      const above = rect.top;
      const up = below < menu.scrollHeight + 18 && above > below;
      menu.style.maxHeight = (up ? above : below) - 18 + "px";
      menu.style.top = (up ? above - menu.offsetHeight - 6 : rect.bottom + 6) + "px";
      menu.style.left = Math.min(rect.left, innerWidth - menu.offsetWidth - 10) + "px";
      trigger.setAttribute("aria-expanded", "true");
      buttons[options.findIndex((o) => o.selected)]?.focus();
      menu.onkeydown = (e) => {
        if (e.key === "Tab") {
          menu.hidePopover();
          trigger.focus();
          return;
        }
        const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
        const next = {
          ArrowDown: (index + 1) % buttons.length,
          ArrowUp: (index + buttons.length - 1) % buttons.length,
          Home: 0,
          End: buttons.length - 1,
        }[e.key];
        if (next !== undefined) {
          e.preventDefault();
          buttons[next].focus();
        }
      };
    }
    let wasOpen = false;
    trigger.onpointerdown = () => {
      wasOpen = menu.matches(":popover-open");
    };
    trigger.onclick = (event) => {
      if (event.detail && wasOpen) menu.hidePopover();
      else open();
    };
    trigger.onkeydown = (e) => {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        open();
      }
    };
    menu.addEventListener("toggle", () => {
      trigger.setAttribute("aria-expanded", String(menu.matches(":popover-open")));
    });
    window.addEventListener("resize", () => menu.hidePopover());
    return trigger;
  });
  function sync() {
    fields.forEach((field, i) => {
      triggers[i].textContent = field.selectedOptions[0].text;
      triggers[i].setAttribute("aria-label", field.getAttribute("aria-label") + ", " + triggers[i].textContent);
    });
  }
  sync();
}

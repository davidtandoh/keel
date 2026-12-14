// Scope xterm's generated rules to CSSOM without changing the real document,
// global prototypes, or the offline CSP. Only nodes created for this terminal
// receive the append adapter; ordinary page styles keep browser CSP checks.
export function terminalDocument(document: Document) {
  const sheets: CSSStyleSheet[] = [];
  function styleNode(element: HTMLElement) {
    const sheet = new CSSStyleSheet();
    sheets.push(sheet);
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    Object.defineProperty(element, "textContent", {
      get: () => "",
      set: (css: string | null) => sheet.replaceSync(css ?? ""),
    });
    return element;
  }
  const proxy = new Proxy(document, {
    get(target, key) {
      if (key === "createElement")
        return (tag: string, options?: ElementCreationOptions) => {
          if (tag.toLowerCase() === "style")
            return styleNode(target.createElement("span"));
          const element = target.createElement(tag, options);
          const append = element.appendChild.bind(element);
          // xterm's viewport creates a style through window.document, then appends
          // it to a node from documentOverride. Convert it before DOM insertion.
          element.appendChild = <T extends Node>(child: T): T => {
            if (child instanceof HTMLStyleElement) {
              const placeholder = target.createElement("span");
              const css = child.textContent;
              styleNode(child);
              child.textContent = css;
              child.remove = () => placeholder.remove();
              append(placeholder);
              return child;
            }
            return append(child);
          };
          return element;
        };
      const value: unknown = Reflect.get(target, key, target);
      return typeof value === "function" ? value.bind(target) : value;
    },
  });
  return {
    document: proxy,
    dispose: () => {
      document.adoptedStyleSheets = document.adoptedStyleSheets.filter(
        (sheet) => !sheets.includes(sheet),
      );
    },
  };
}

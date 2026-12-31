import { isWebUrl } from "../../services/taskBrowser";

const XLINK = "http://www.w3.org/1999/xlink";

/** The web address of the link at `target`, which in a diagram can be an SVG one. */
export function clickedWebLink(target: EventTarget): string | null {
  const link = target instanceof Element ? target.closest("a") : null;
  const href = link?.getAttribute("href") ?? link?.getAttributeNS(XLINK, "href");
  return href && isWebUrl(href) ? href : null;
}

declare namespace App {
  interface Locals {
    /** The Markdown twin of the current docs page, set by the Starlight route middleware. */
    markdownHref?: string;
  }
}

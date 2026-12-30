/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

// https://html.spec.whatwg.org/multipage/common-dom-interfaces.html#htmlallcollection

[Exposed=Window]
interface HTMLAllCollection {
  readonly attribute unsigned long length;
  Element? item(optional unsigned long index);
  Element? namedItem(DOMString name);
};

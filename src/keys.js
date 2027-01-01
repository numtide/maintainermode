// Keyboard shortcuts in the style of GitHub. `?` lists them.
//
// A page needs no script of its own: a list row is a `main .Box-row` with
// an `a.Link--primary`, and an element with `data-hotkey="x"` is clicked by
// `x`, the one in the selected row first. Keys typed into a field are never
// read, except Esc and the arrows of the search suggestions.
(function () {
  "use strict";

  var GO = {
    h: ["/", "Home"],
    d: ["/", "Home"],
    r: ["/review", "Review"],
    p: ["/packages", "Packages"],
    s: ["/state", "nixpkgs"],
    n: ["/inbox", "Inbox"],
    i: ["/inbox", "Inbox"],
  };
  var GO_HELP = [
    ["h", "Home"],
    ["r", "Review"],
    ["p", "Packages"],
    ["s", "nixpkgs"],
    ["n", "Inbox"],
  ];

  function visible(el) {
    return !!(el && el.offsetParent);
  }
  function typing(t) {
    return (
      t && (t.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName))
    );
  }
  function searchBox() {
    return [].find.call(
      document.querySelectorAll("input[data-search]"),
      visible,
    );
  }
  function rows() {
    return [].filter.call(
      document.querySelectorAll("main .Box-row"),
      function (r) {
        return visible(r) && r.querySelector("a.Link--primary");
      },
    );
  }

  var sel = null;
  function select(r) {
    if (sel) sel.classList.remove("key-sel");
    sel = r;
    if (!r) return;
    r.classList.add("key-sel");
    if (!r.hasAttribute("tabindex")) r.setAttribute("tabindex", "-1");
    r.focus({ preventScroll: true });
    r.scrollIntoView({ block: "nearest" });
  }
  function move(by) {
    var L = rows();
    if (!L.length) return false;
    var i = L.indexOf(sel);
    i =
      i < 0
        ? by > 0
          ? 0
          : L.length - 1
        : Math.max(0, Math.min(L.length - 1, i + by));
    select(L[i]);
    return true;
  }

  function hotkeys() {
    return [].filter.call(document.querySelectorAll("[data-hotkey]"), visible);
  }
  function hotkey(k) {
    var all = hotkeys().filter(function (el) {
      return el.getAttribute("data-hotkey") === k;
    });
    var inRow =
      sel &&
      all.find(function (el) {
        return sel.contains(el);
      });
    var free = all.find(function (el) {
      return !el.closest("main .Box-row");
    });
    var el = inRow || free;
    if (!el) return false;
    if (/^(INPUT|TEXTAREA|SELECT)$/.test(el.tagName) && el.type !== "checkbox")
      el.focus();
    else el.click();
    return true;
  }
  function describe(el) {
    return (
      el.getAttribute("data-hotkey-label") ||
      el.getAttribute("title") ||
      el.getAttribute("aria-label") ||
      el.textContent.trim()
    );
  }

  var help = null;
  function kbd(keys) {
    return keys
      .split(" ")
      .map(function (k) {
        return "<kbd>" + k + "</kbd>";
      })
      .join(" ");
  }
  function esc(s) {
    return s.replace(/[&<>"]/g, function (c) {
      return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c];
    });
  }
  function showHelp() {
    if (help && help.open) return help.close();
    var site = [
      ["/ or s", "Search"],
      ["?", "Show this list"],
      ["Esc", "Close, leave the search box or clear the selection"],
    ];
    GO_HELP.forEach(function (g) {
      site.push(["g " + g[0], "Go to " + g[1]]);
    });
    var list = rows().length
      ? [
          ["j", "Select the next row"],
          ["k", "Select the row before"],
          ["o or Enter", "Open the selected row"],
        ]
      : [];
    var seen = {};
    var page = [];
    hotkeys().forEach(function (el) {
      var k = el.getAttribute("data-hotkey");
      if (seen[k]) return;
      seen[k] = 1;
      page.push([k, describe(el)]);
    });
    var html =
      '<form method="dialog" class="keys-head"><h2>Keyboard shortcuts</h2>' +
      '<button class="btn btn-sm" aria-label="Close">Close</button></form>';
    [
      ["Site", site],
      ["Lists", list],
      ["This page", page],
    ].forEach(function (s) {
      if (!s[1].length) return;
      html += "<h3>" + s[0] + "</h3><dl>";
      s[1].forEach(function (r) {
        html +=
          "<dt>" +
          r[0].split(" or ").map(kbd).join(" or ") +
          "</dt><dd>" +
          esc(r[1]) +
          "</dd>";
      });
      html += "</dl>";
    });
    if (!help) {
      help = document.createElement("dialog");
      help.className = "keys-help";
      help.setAttribute("aria-label", "Keyboard shortcuts");
      document.body.appendChild(help);
    }
    help.innerHTML = html;
    help.showModal();
  }

  var g = 0;
  document.addEventListener("keydown", function (e) {
    if (e.ctrlKey || e.metaKey || e.altKey || e.defaultPrevented) return;
    var t = e.target,
      k = e.key;
    if (typing(t)) {
      if (k === "Escape" && t.hasAttribute("data-search")) {
        t.blur();
        e.preventDefault();
      }
      return;
    }
    if (
      k === "Enter" &&
      t &&
      t.closest &&
      t.closest("a,button,summary") &&
      t !== sel
    )
      return;
    if (g && Date.now() - g < 1500 && GO[k]) {
      g = 0;
      location.href = GO[k][0];
    } else if (k === "g") {
      g = Date.now();
    } else if (k === "/" || k === "s") {
      var box = searchBox();
      if (box) {
        box.focus();
        box.select();
      } else location.href = "/search";
    } else if (k === "?") {
      showHelp();
    } else if (k === "j") {
      if (!move(1)) return;
    } else if (k === "k") {
      if (!move(-1)) return;
    } else if ((k === "o" || k === "Enter") && sel) {
      var a = sel.querySelector("a.Link--primary");
      if (!a) return;
      location.href = a.href;
    } else if (k === "Escape" && sel) {
      select(null);
      document.activeElement && document.activeElement.blur();
    } else if (k.length === 1 && hotkey(k)) {
      // done
    } else return;
    if (k !== "g") g = 0;
    e.preventDefault();
  });

  // Suggestions under each search box, as GitHub's "Jump to".
  var KIND = { pkg: "Package", module: "Module", area: "Directory" };
  // The values of a qualifier being typed (search.rs, catalog/filter.rs).
  var WORDS = {
    is: [
      ["outdated", "upstream has a newer version"],
      ["vulnerable", "an open advisory can affect master"],
      ["backport", "fixed in master, a channel still affected"],
      ["broken", "meta.broken"],
      ["insecure", "meta.knownVulnerabilities"],
      ["unfree", "an unfree license"],
      ["unmaintained", "no maintainer and no team"],
      ["failed", "its last Hydra build failed"],
      ["blocked", "a dependency fails on Hydra"],
      ["updates", "the update bot failed on it"],
    ],
    has: [
      ["maintainer", "someone in meta.maintainers"],
      ["team", "a team in meta.teams"],
      ["pr", "an open pull request touches it"],
      ["issue", "an open issue names it"],
      ["gaps", "packaging gaps"],
      ["advisory", "the same as is:vulnerable"],
      ["newer", "the same as is:outdated"],
    ],
    sort: [
      ["pressing", "the highest risk first"],
      ["az", "by name"],
    ],
    order: [["reverse", "the other way round"]],
  };
  // The qualifiers the card offers in an empty box, or after a space, with
  // what each does (catalog/filter.rs). Picking one writes it in the box.
  var QUALIFIERS = [
    ["is:", "a trait: outdated, vulnerable, broken, unmaintained…"],
    ["-is:", "without the trait"],
    ["has:", "an open PR, an issue, a maintainer, packaging gaps…"],
    ["-has:", "without one"],
    ["in:", "a package set, such as python3Packages"],
    ["by:", "a maintainer; maintainer:none for no maintainer"],
    ["-maintainer:", "a maintainer left out"],
    ["team:", "the packages of a team; team:none for no team"],
    ["-team:", "a team left out"],
    ["sort:", "the order: pressing (the default) or az"],
    ["order:", "order:reverse turns it round"],
  ];
  // The last word of q as a qualifier with a value to finish: [sign+key,
  // typed value, the text before it], or null.
  function qualifier(q) {
    var m = q.match(/(^|\s)(-?)(is|has|sort|order):([a-z-]*)$/i);
    if (!m) return null;
    var head = q.slice(0, q.length - (m[2] + m[3] + ":" + m[4]).length);
    return [m[2] + m[3].toLowerCase(), m[4].toLowerCase(), head];
  }
  function suggest(input) {
    var form = input.form,
      list = document.createElement("ul"),
      timer = 0,
      items = [],
      at = -1,
      asked = null;
    list.className = "suggest";
    list.id = "suggest-" + Math.random().toString(36).slice(2);
    list.setAttribute("role", "listbox");
    list.hidden = true;
    form.appendChild(list);
    input.setAttribute("role", "combobox");
    input.setAttribute("aria-autocomplete", "list");
    input.setAttribute("aria-controls", list.id);
    input.setAttribute("aria-expanded", "false");

    function close() {
      list.hidden = true;
      at = -1;
      input.setAttribute("aria-expanded", "false");
      input.removeAttribute("aria-activedescendant");
    }
    function mark(i) {
      at = i;
      [].forEach.call(list.children, function (li, j) {
        li.setAttribute("aria-selected", j === i ? "true" : "false");
      });
      if (i >= 0)
        input.setAttribute("aria-activedescendant", list.children[i].id);
      else input.removeAttribute("aria-activedescendant");
    }
    function render(q, v) {
      // A last word that begins a qualifier (-h, tea) offers it first.
      items = card(input.value.replace(/^\s+/, ""));
      (v.results || []).forEach(function (r) {
        items.push([r.name, KIND[r.kind] || "", r.url]);
      });
      (v.people || []).forEach(function (p) {
        items.push(["@" + p.login, "Person", p.url]);
      });
      (v.pull_requests || []).forEach(function (p) {
        items.push(["#" + p.number + " " + p.title, "Pull request", p.url]);
      });
      (v.advisories || []).forEach(function (a) {
        items.push([
          a.id + (a.title ? " " + a.title : ""),
          "Advisory",
          "/search?q=" + encodeURIComponent(a.id),
        ]);
      });
      items.push([
        "All results for “" + q + "”",
        "Search",
        "/search?q=" + encodeURIComponent(q),
      ]);
      show(items);
    }
    // A pick of the card goes in the box, not to a page: the text ends
    // with a space when the word is whole, and the menu asks again.
    function put(text) {
      input.value = text;
      input.setSelectionRange(text.length, text.length);
      asked = null;
      ask();
    }
    // The list drawn from items: [name, kind, url, put] each; one with
    // put goes in the box instead of to a page.
    function show(found) {
      items = found;
      list.innerHTML = items
        .map(function (it, i) {
          return (
            '<li role="option" id="' +
            list.id +
            "-" +
            i +
            '"><a href="' +
            esc(it[2] || "#") +
            '" tabindex="-1"' +
            (it[3] ? ' data-put="' + esc(it[3]) + '"' : "") +
            ">" +
            '<span class="suggest-name">' +
            esc(it[0]) +
            '</span><span class="suggest-kind">' +
            esc(it[1]) +
            "</span></a></li>"
          );
        })
        .join("");
      list.hidden = false;
      input.setAttribute("aria-expanded", "true");
      mark(-1);
    }
    // The card: the qualifiers that start with the word being typed, each
    // written after what is before it in the box.
    function card(raw) {
      var typed = raw.replace(/^[\s\S]*\s/, "").toLowerCase();
      var before = raw.slice(0, raw.length - typed.length);
      var found = QUALIFIERS.filter(function (k) {
        return k[0].indexOf(typed) === 0;
      }).map(function (k) {
        return [k[0], k[1], "", before + k[0]];
      });
      if (!typed) found.push(["How to search", "Help", "/search", ""]);
      return found;
    }
    function ask() {
      var raw = input.value.replace(/^\s+/, "");
      var q = raw.trim();
      if (q === asked) return;
      asked = q;
      // An empty box, or a new word: the card.
      if (!q || /\s$/.test(raw)) return show(card(raw));
      var word = qualifier(q);
      if (word) {
        var found = WORDS[word[0].replace(/^-/, "")].filter(function (w) {
          return w[0].indexOf(word[1]) === 0 && w[0] !== word[1];
        });
        if (!found.length) return close();
        items = found.map(function (w) {
          var whole = word[2] + word[0] + ":" + w[0];
          return [whole, w[1], "", whole + " "];
        });
        return show(items);
      }
      // A key with free values (in:, by:, team:): nothing to offer.
      if (/(^|\s)-?(in|by|team|maintainer):\S*$/i.test(raw)) return close();
      // One letter, or a sign: the qualifiers it begins; a name needs two.
      if (q.length < 2) {
        var starts = card(raw);
        return starts.length ? show(starts) : close();
      }
      fetch("/api/v1/search?limit=5&q=" + encodeURIComponent(q), {
        headers: { Accept: "application/json" },
      })
        .then(function (r) {
          return r.ok ? r.json() : null;
        })
        .then(function (v) {
          if (v && input.value.trim() === q && document.activeElement === input)
            render(q, v);
        })
        .catch(function () {});
    }
    input.addEventListener("input", function () {
      clearTimeout(timer);
      asked = null;
      timer = setTimeout(ask, 150);
    });
    input.addEventListener("focus", function () {
      asked = null;
      ask();
    });
    list.addEventListener("click", function (e) {
      var a = e.target.closest("a[data-put]");
      if (!a) return;
      e.preventDefault();
      put(a.getAttribute("data-put"));
    });
    // Without this, a press held longer than a tap blurs the input, the list
    // closes, and the click never reaches the link.
    list.addEventListener("mousedown", function (e) {
      e.preventDefault();
    });
    input.addEventListener("blur", function () {
      close();
      asked = null;
    });
    input.addEventListener("keydown", function (e) {
      if (list.hidden) return;
      var n = list.children.length;
      if (e.key === "ArrowDown" || (e.ctrlKey && e.key === "n"))
        mark((at + 1) % n);
      else if (e.key === "ArrowUp" || (e.ctrlKey && e.key === "p"))
        mark(at <= 0 ? n - 1 : at - 1);
      else if (
        (e.key === "Enter" || e.key === "Tab") &&
        at >= 0 &&
        items[at][3]
      )
        put(items[at][3]);
      else if (e.key === "Enter" && at >= 0) location.href = items[at][2];
      else if (e.key === "Escape") close();
      else return;
      e.preventDefault();
      e.stopPropagation();
    });
  }
  [].forEach.call(document.querySelectorAll("input[data-search]"), suggest);

  // A checkbox with `data-check-all="<form id>"` checks or clears every
  // checkbox of that form, also one that names the form with `form=`; a
  // button with `data-needs-checked` in the form is on while one is checked.
  [].forEach.call(
    document.querySelectorAll("[data-check-all]"),
    function (all) {
      var form = document.getElementById(all.getAttribute("data-check-all"));
      if (!form) return;
      var need = form.querySelector("[data-needs-checked]");
      function boxes() {
        return [].filter.call(form.elements, function (el) {
          return el.type === "checkbox";
        });
      }
      function sync() {
        var b = boxes();
        var n = b.filter(function (x) {
          return x.checked;
        }).length;
        if (need) need.disabled = n === 0;
        all.checked = n > 0 && n === b.length;
        all.indeterminate = n > 0 && n < b.length;
      }
      all.addEventListener("change", function () {
        boxes().forEach(function (x) {
          x.checked = all.checked;
        });
        sync();
      });
      document.addEventListener("change", function (e) {
        if (e.target !== all && e.target.form === form) sync();
      });
      sync();
    },
  );

  // A page sends what it knows at once; a slow source, such as Hydra,
  // comes after, in place of each `data-part` element.
  [].forEach.call(document.querySelectorAll("[data-part]"), function (el) {
    fetch(el.getAttribute("data-part"))
      .then(function (r) {
        return r.ok ? r.text() : null;
      })
      .then(function (t) {
        if (t !== null) el.outerHTML = t;
      })
      .catch(function () {});
  });
})();

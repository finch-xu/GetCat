(function (recordTest) {
  "use strict";

  function fmt(v) {
    if (v === undefined) return "undefined";
    if (v === null) return "null";
    if (typeof v === "string") return JSON.stringify(v);
    if (typeof v === "number" || typeof v === "boolean" || typeof v === "bigint") {
      return String(v);
    }
    if (v instanceof RegExp) return String(v);
    try {
      const s = JSON.stringify(v);
      return s !== undefined ? s : String(v);
    } catch (_) {
      return String(v);
    }
  }

  function deepEqual(a, b, seen) {
    if (Object.is(a, b)) return true;
    if (a === null || b === null || typeof a !== "object" || typeof b !== "object") {
      return false;
    }
    if (a instanceof Date && b instanceof Date) {
      return Object.is(a.getTime(), b.getTime());
    }
    if (a instanceof RegExp && b instanceof RegExp) {
      return a.source === b.source && a.flags === b.flags;
    }
    if (Array.isArray(a) !== Array.isArray(b)) return false;

    seen = seen || [];
    for (let i = 0; i < seen.length; i++) {
      if (seen[i][0] === a && seen[i][1] === b) return true;
    }
    seen.push([a, b]);

    if (Array.isArray(a)) {
      if (a.length !== b.length) return false;
      for (let i = 0; i < a.length; i++) {
        if (!deepEqual(a[i], b[i], seen)) return false;
      }
      return true;
    }

    const keysA = Object.keys(a);
    const keysB = Object.keys(b);
    if (keysA.length !== keysB.length) return false;
    for (let i = 0; i < keysA.length; i++) {
      const k = keysA[i];
      if (!Object.prototype.hasOwnProperty.call(b, k)) return false;
      if (!deepEqual(a[k], b[k], seen)) return false;
    }
    return true;
  }

  function getPath(obj, path) {
    if (obj === null || obj === undefined) return [false, undefined];
    const parts = String(path).split(".");
    let cur = obj;
    for (let i = 0; i < parts.length; i++) {
      const key = parts[i];
      if (cur === null || cur === undefined || (typeof cur !== "object" && typeof cur !== "function")) {
        return [false, undefined];
      }
      if (!(key in cur)) return [false, undefined];
      cur = cur[key];
    }
    return [true, cur];
  }

  function makeMatchers(actual, negated) {
    function check(pass, messageIfFail, messageIfNotFail) {
      if (negated ? pass : !pass) {
        throw new Error(negated ? messageIfNotFail : messageIfFail);
      }
    }

    const api = {
      toBe(expected) {
        check(
          Object.is(actual, expected),
          "Expected " + fmt(actual) + " to be " + fmt(expected),
          "Expected " + fmt(actual) + " not to be " + fmt(expected)
        );
      },
      toEqual(expected) {
        check(
          deepEqual(actual, expected),
          "Expected " + fmt(actual) + " to equal " + fmt(expected),
          "Expected " + fmt(actual) + " not to equal " + fmt(expected)
        );
      },
      toContain(item) {
        let ok = false;
        if (typeof actual === "string") {
          ok = actual.includes(String(item));
        } else if (Array.isArray(actual)) {
          ok = actual.some((el) => Object.is(el, item) || deepEqual(el, item));
        } else {
          throw new Error("toContain() requires a string or array, got " + typeof actual);
        }
        check(
          ok,
          "Expected " + fmt(actual) + " to contain " + fmt(item),
          "Expected " + fmt(actual) + " not to contain " + fmt(item)
        );
      },
      toBeDefined() {
        check(
          actual !== undefined,
          "Expected value to be defined",
          "Expected " + fmt(actual) + " to be undefined"
        );
      },
      toBeUndefined() {
        check(
          actual === undefined,
          "Expected " + fmt(actual) + " to be undefined",
          "Expected value not to be undefined"
        );
      },
      toBeNull() {
        check(
          actual === null,
          "Expected " + fmt(actual) + " to be null",
          "Expected value not to be null"
        );
      },
      toBeTruthy() {
        check(
          Boolean(actual),
          "Expected " + fmt(actual) + " to be truthy",
          "Expected " + fmt(actual) + " not to be truthy"
        );
      },
      toBeFalsy() {
        check(
          !actual,
          "Expected " + fmt(actual) + " to be falsy",
          "Expected " + fmt(actual) + " not to be falsy"
        );
      },
      toBeGreaterThan(n) {
        check(
          typeof actual === "number" && actual > n,
          "Expected " + fmt(actual) + " to be > " + fmt(n),
          "Expected " + fmt(actual) + " not to be > " + fmt(n)
        );
      },
      toBeGreaterThanOrEqual(n) {
        check(
          typeof actual === "number" && actual >= n,
          "Expected " + fmt(actual) + " to be >= " + fmt(n),
          "Expected " + fmt(actual) + " not to be >= " + fmt(n)
        );
      },
      toBeLessThan(n) {
        check(
          typeof actual === "number" && actual < n,
          "Expected " + fmt(actual) + " to be < " + fmt(n),
          "Expected " + fmt(actual) + " not to be < " + fmt(n)
        );
      },
      toBeLessThanOrEqual(n) {
        check(
          typeof actual === "number" && actual <= n,
          "Expected " + fmt(actual) + " to be <= " + fmt(n),
          "Expected " + fmt(actual) + " not to be <= " + fmt(n)
        );
      },
      toHaveLength(n) {
        const len = actual != null ? actual.length : undefined;
        check(
          typeof len === "number" && len === n,
          "Expected length " + fmt(n) + ", got " + fmt(len),
          "Expected length not to be " + fmt(n)
        );
      },
      toMatch(pattern) {
        const str = String(actual);
        const ok = pattern instanceof RegExp ? pattern.test(str) : str.includes(String(pattern));
        check(
          ok,
          "Expected " + fmt(actual) + " to match " + String(pattern),
          "Expected " + fmt(actual) + " not to match " + String(pattern)
        );
      },
      toHaveProperty(path, expected) {
        const hasExpected = arguments.length >= 2;
        const found = getPath(actual, path);
        if (!hasExpected) {
          check(
            found[0],
            "Expected object to have property " + fmt(path),
            "Expected object not to have property " + fmt(path)
          );
        } else {
          check(
            found[0] && deepEqual(found[1], expected),
            "Expected property " + fmt(path) + " to equal " + fmt(expected) + ", got " + fmt(found[1]),
            "Expected property " + fmt(path) + " not to equal " + fmt(expected)
          );
        }
      },
    };

    if (!negated) {
      Object.defineProperty(api, "not", {
        enumerable: true,
        get() {
          return makeMatchers(actual, true);
        },
      });
    }
    return api;
  }

  globalThis.expect = function (actual) {
    return makeMatchers(actual, false);
  };

  globalThis.test = function (name, fn) {
    if (typeof fn !== "function") {
      throw new TypeError("test(name, fn) requires a function as second argument");
    }
    const label = String(name);
    try {
      fn();
      recordTest(label, true, null);
    } catch (err) {
      const msg = err && err.message !== undefined ? String(err.message) : String(err);
      recordTest(label, false, msg);
    }
  };
})

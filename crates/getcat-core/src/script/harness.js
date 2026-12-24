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

  // --- Postman pm.* compatibility shim ---

  function chaiTypeOf(v) {
    if (v === null) return "null";
    if (v === undefined) return "undefined";
    if (Array.isArray(v)) return "array";
    if (v instanceof Date) return "date";
    if (v instanceof RegExp) return "regexp";
    return typeof v;
  }

  function makeChai(actual, negated, deep) {
    function check(pass, messageIfFail, messageIfNotFail) {
      if (negated ? pass : !pass) {
        throw new Error(negated ? messageIfNotFail : messageIfFail);
      }
    }

    const chain = {
      equal(expected) {
        const ok = deep ? deepEqual(actual, expected) : actual === expected;
        check(
          ok,
          "Expected " + fmt(actual) + " to equal " + fmt(expected),
          "Expected " + fmt(actual) + " not to equal " + fmt(expected)
        );
        return chain;
      },
      equals(expected) {
        return chain.equal(expected);
      },
      eq(expected) {
        return chain.equal(expected);
      },
      eql(expected) {
        check(
          deepEqual(actual, expected),
          "Expected " + fmt(actual) + " to deeply equal " + fmt(expected),
          "Expected " + fmt(actual) + " not to deeply equal " + fmt(expected)
        );
        return chain;
      },
      eqls(expected) {
        return chain.eql(expected);
      },
      include(item) {
        let ok = false;
        if (typeof actual === "string") {
          ok = actual.includes(String(item));
        } else if (Array.isArray(actual)) {
          ok = actual.some((el) => el === item || deepEqual(el, item));
        } else if (actual !== null && typeof actual === "object") {
          if (item !== null && typeof item === "object") {
            ok = Object.keys(item).every(
              (k) => Object.prototype.hasOwnProperty.call(actual, k) && deepEqual(actual[k], item[k])
            );
          } else {
            ok = Object.prototype.hasOwnProperty.call(actual, String(item));
          }
        } else {
          throw new Error("include() requires a string, array, or object, got " + typeof actual);
        }
        check(
          ok,
          "Expected " + fmt(actual) + " to include " + fmt(item),
          "Expected " + fmt(actual) + " not to include " + fmt(item)
        );
        return chain;
      },
      includes(item) {
        return chain.include(item);
      },
      contain(item) {
        return chain.include(item);
      },
      contains(item) {
        return chain.include(item);
      },
      a(type) {
        const expectedType = String(type).toLowerCase();
        const gotType = chaiTypeOf(actual);
        check(
          gotType === expectedType,
          "Expected " + fmt(actual) + " to be a " + expectedType + ", got " + gotType,
          "Expected " + fmt(actual) + " not to be a " + expectedType
        );
        return chain;
      },
      an(type) {
        return chain.a(type);
      },
      property(name, expected) {
        const hasExpected = arguments.length >= 2;
        const propName = String(name);
        let found = false;
        let propVal = undefined;
        if (actual !== null && actual !== undefined && (typeof actual === "object" || typeof actual === "function")) {
          if (propName in actual) {
            found = true;
            propVal = actual[propName];
          } else if (propName.includes(".")) {
            const res = getPath(actual, propName);
            found = res[0];
            propVal = res[1];
          }
        }
        if (!hasExpected) {
          check(
            found,
            "Expected " + fmt(actual) + " to have property " + fmt(propName),
            "Expected " + fmt(actual) + " not to have property " + fmt(propName)
          );
        } else {
          const valMatch = deep ? deepEqual(propVal, expected) : (propVal === expected || deepEqual(propVal, expected));
          check(
            found && valMatch,
            "Expected property " + fmt(propName) + " to equal " + fmt(expected) + ", got " + fmt(propVal),
            "Expected property " + fmt(propName) + " not to equal " + fmt(expected)
          );
        }
        return makeChai(propVal, false, false);
      },
      lengthOf(n) {
        const len = actual != null ? actual.length : undefined;
        check(
          typeof len === "number" && len === n,
          "Expected length " + fmt(n) + ", got " + fmt(len),
          "Expected length not to be " + fmt(n)
        );
        return chain;
      },
      length(n) {
        return chain.lengthOf(n);
      },
      match(re) {
        const str = String(actual);
        const ok = re instanceof RegExp ? re.test(str) : str.includes(String(re));
        check(
          ok,
          "Expected " + fmt(actual) + " to match " + String(re),
          "Expected " + fmt(actual) + " not to match " + String(re)
        );
        return chain;
      },
      above(n) {
        check(
          typeof actual === "number" && actual > n,
          "Expected " + fmt(actual) + " to be above " + fmt(n),
          "Expected " + fmt(actual) + " not to be above " + fmt(n)
        );
        return chain;
      },
      gt(n) {
        return chain.above(n);
      },
      greaterThan(n) {
        return chain.above(n);
      },
      least(n) {
        check(
          typeof actual === "number" && actual >= n,
          "Expected " + fmt(actual) + " to be at least " + fmt(n),
          "Expected " + fmt(actual) + " not to be at least " + fmt(n)
        );
        return chain;
      },
      gte(n) {
        return chain.least(n);
      },
      below(n) {
        check(
          typeof actual === "number" && actual < n,
          "Expected " + fmt(actual) + " to be below " + fmt(n),
          "Expected " + fmt(actual) + " not to be below " + fmt(n)
        );
        return chain;
      },
      lt(n) {
        return chain.below(n);
      },
      lessThan(n) {
        return chain.below(n);
      },
      most(n) {
        check(
          typeof actual === "number" && actual <= n,
          "Expected " + fmt(actual) + " to be at most " + fmt(n),
          "Expected " + fmt(actual) + " not to be at most " + fmt(n)
        );
        return chain;
      },
      lte(n) {
        return chain.most(n);
      },
      within(start, finish) {
        check(
          typeof actual === "number" && actual >= start && actual <= finish,
          "Expected " + fmt(actual) + " to be within " + fmt(start) + ".." + fmt(finish),
          "Expected " + fmt(actual) + " not to be within " + fmt(start) + ".." + fmt(finish)
        );
        return chain;
      },
      oneOf(list) {
        const ok = Array.isArray(list) && list.includes(actual);
        check(
          ok,
          "Expected " + fmt(actual) + " to be one of " + fmt(list),
          "Expected " + fmt(actual) + " not to be one of " + fmt(list)
        );
        return chain;
      },
      keys() {
        const expected =
          arguments.length === 1 && Array.isArray(arguments[0])
            ? arguments[0].map(String)
            : Array.prototype.slice.call(arguments).map(String);
        const actualKeys = actual != null && typeof actual === "object" ? Object.keys(actual) : [];
        const ok =
          actualKeys.length === expected.length &&
          expected.every((k) => actualKeys.includes(k));
        check(
          ok,
          "Expected keys " + fmt(expected) + ", got " + fmt(actualKeys),
          "Expected keys not to equal " + fmt(expected)
        );
        return chain;
      },
      throw(expected) {
        if (typeof actual !== "function") {
          throw new Error("throw() requires a function");
        }
        let threw = false;
        let caught = null;
        try {
          actual();
        } catch (err) {
          threw = true;
          caught = err;
        }
        let ok = threw;
        if (ok && expected !== undefined) {
          const msg = caught && caught.message !== undefined ? String(caught.message) : String(caught);
          ok = expected instanceof RegExp ? expected.test(msg) : msg.includes(String(expected));
        }
        check(
          ok,
          "Expected function to throw",
          "Expected function not to throw"
        );
        return chain;
      },
    };

    const passthrough = [
      "to", "be", "been", "is", "that", "which", "and",
      "has", "have", "with", "at", "of", "same", "but", "does", "still", "also",
    ];
    for (let i = 0; i < passthrough.length; i++) {
      Object.defineProperty(chain, passthrough[i], {
        enumerable: true,
        get() {
          return chain;
        },
      });
    }

    Object.defineProperty(chain, "not", {
      enumerable: true,
      get() {
        return makeChai(actual, !negated, deep);
      },
    });
    Object.defineProperty(chain, "deep", {
      enumerable: true,
      get() {
        return makeChai(actual, negated, true);
      },
    });
    Object.defineProperty(chain, "ok", {
      enumerable: true,
      get() {
        check(
          Boolean(actual),
          "Expected " + fmt(actual) + " to be truthy",
          "Expected " + fmt(actual) + " to be falsy"
        );
        return chain;
      },
    });
    Object.defineProperty(chain, "true", {
      enumerable: true,
      get() {
        check(
          actual === true,
          "Expected " + fmt(actual) + " to be true",
          "Expected " + fmt(actual) + " not to be true"
        );
        return chain;
      },
    });
    Object.defineProperty(chain, "false", {
      enumerable: true,
      get() {
        check(
          actual === false,
          "Expected " + fmt(actual) + " to be false",
          "Expected " + fmt(actual) + " not to be false"
        );
        return chain;
      },
    });
    Object.defineProperty(chain, "null", {
      enumerable: true,
      get() {
        check(
          actual === null,
          "Expected " + fmt(actual) + " to be null",
          "Expected " + fmt(actual) + " not to be null"
        );
        return chain;
      },
    });
    Object.defineProperty(chain, "undefined", {
      enumerable: true,
      get() {
        check(
          actual === undefined,
          "Expected " + fmt(actual) + " to be undefined",
          "Expected " + fmt(actual) + " not to be undefined"
        );
        return chain;
      },
    });
    Object.defineProperty(chain, "NaN", {
      enumerable: true,
      get() {
        check(
          Number.isNaN(actual),
          "Expected " + fmt(actual) + " to be NaN",
          "Expected " + fmt(actual) + " not to be NaN"
        );
        return chain;
      },
    });
    Object.defineProperty(chain, "exist", {
      enumerable: true,
      get() {
        check(
          actual !== null && actual !== undefined,
          "Expected " + fmt(actual) + " to exist",
          "Expected " + fmt(actual) + " not to exist"
        );
        return chain;
      },
    });
    Object.defineProperty(chain, "empty", {
      enumerable: true,
      get() {
        let isEmpty = false;
        if (typeof actual === "string" || Array.isArray(actual)) {
          isEmpty = actual.length === 0;
        } else if (actual !== null && typeof actual === "object") {
          isEmpty = Object.keys(actual).length === 0;
        }
        check(
          isEmpty,
          "Expected " + fmt(actual) + " to be empty",
          "Expected " + fmt(actual) + " not to be empty"
        );
        return chain;
      },
    });

    return chain;
  }

  function wrapScope(scopeObj) {
    return {
      get(key) {
        return scopeObj.get(String(key));
      },
      set(key, value) {
        return scopeObj.set(String(key), value === undefined ? "" : String(value));
      },
      unset(key) {
        return scopeObj.unset(String(key));
      },
      has(key) {
        const v = scopeObj.get(String(key));
        return v !== undefined && v !== null;
      },
    };
  }

  const localVars = Object.create(null);
  const pmVariables = {
    get(key) {
      const k = String(key);
      if (Object.prototype.hasOwnProperty.call(localVars, k)) {
        return localVars[k];
      }
      return globalThis.vars ? globalThis.vars.get(k) : undefined;
    },
    set(key, value) {
      localVars[String(key)] = value === undefined ? "" : String(value);
    },
    unset(key) {
      delete localVars[String(key)];
    },
    has(key) {
      const k = String(key);
      if (Object.prototype.hasOwnProperty.call(localVars, k)) {
        return true;
      }
      const v = globalThis.vars ? globalThis.vars.get(k) : undefined;
      return v !== undefined && v !== null;
    },
  };

  function makeResponseTo(resp, negated) {
    function check(pass, msgFail, msgNotFail) {
      if (negated ? pass : !pass) {
        throw new Error(negated ? msgNotFail : msgFail);
      }
    }

    const toApi = {
      status(expected) {
        const ok =
          typeof expected === "number"
            ? resp.status === expected
            : String(resp.statusText).toLowerCase() === String(expected).toLowerCase();
        check(
          ok,
          "Expected response to have status " + fmt(expected) + ", got " + fmt(resp.status) + " " + fmt(resp.statusText),
          "Expected response not to have status " + fmt(expected)
        );
        return toApi;
      },
      header(name, expectedValue) {
        const actualVal = resp.header(String(name));
        const hasHeader = actualVal !== undefined && actualVal !== null;
        if (arguments.length < 2) {
          check(
            hasHeader,
            "Expected response to have header " + fmt(name),
            "Expected response not to have header " + fmt(name)
          );
        } else {
          check(
            hasHeader && actualVal === String(expectedValue),
            "Expected response header " + fmt(name) + " to be " + fmt(expectedValue) + ", got " + fmt(actualVal),
            "Expected response header " + fmt(name) + " not to be " + fmt(expectedValue)
          );
        }
        return toApi;
      },
      body(expected) {
        const txt = resp.text();
        if (arguments.length === 0) {
          check(txt.length > 0, "Expected response to have body", "Expected response not to have body");
        } else if (expected instanceof RegExp) {
          check(expected.test(txt), "Expected response body to match " + String(expected), "Expected response body not to match " + String(expected));
        } else {
          check(txt === String(expected), "Expected response body to equal " + fmt(expected), "Expected response body not to equal " + fmt(expected));
        }
        return toApi;
      },
      jsonBody(path, expected) {
        const parsed = resp.json();
        if (arguments.length === 0) {
          check(parsed !== undefined, "Expected response to have JSON body", "Expected response not to have JSON body");
        } else if (arguments.length === 1) {
          const found = getPath(parsed, path);
          check(found[0], "Expected JSON body to have property " + fmt(path), "Expected JSON body not to have property " + fmt(path));
        } else {
          const found = getPath(parsed, path);
          check(
            found[0] && deepEqual(found[1], expected),
            "Expected JSON body property " + fmt(path) + " to equal " + fmt(expected) + ", got " + fmt(found[1]),
            "Expected JSON body property " + fmt(path) + " not to equal " + fmt(expected)
          );
        }
        return toApi;
      },
    };

    Object.defineProperty(toApi, "have", { enumerable: true, get() { return toApi; } });
    Object.defineProperty(toApi, "be", { enumerable: true, get() { return toApi; } });
    Object.defineProperty(toApi, "not", {
      enumerable: true,
      get() { return makeResponseTo(resp, !negated); },
    });
    Object.defineProperty(toApi, "ok", {
      enumerable: true,
      get() {
        check(
          resp.status >= 200 && resp.status < 300,
          "Expected response to be ok (2xx), got " + fmt(resp.status),
          "Expected response not to be ok (2xx)"
        );
        return toApi;
      },
    });
    Object.defineProperty(toApi, "success", {
      enumerable: true,
      get() {
        return toApi.ok;
      },
    });
    Object.defineProperty(toApi, "error", {
      enumerable: true,
      get() {
        check(
          resp.status >= 400 && resp.status < 600,
          "Expected response to be an error (4xx/5xx), got " + fmt(resp.status),
          "Expected response not to be an error (4xx/5xx)"
        );
        return toApi;
      },
    });
    Object.defineProperty(toApi, "clientError", {
      enumerable: true,
      get() {
        check(
          resp.status >= 400 && resp.status < 500,
          "Expected response to be a client error (4xx), got " + fmt(resp.status),
          "Expected response not to be a client error (4xx)"
        );
        return toApi;
      },
    });
    Object.defineProperty(toApi, "serverError", {
      enumerable: true,
      get() {
        check(
          resp.status >= 500 && resp.status < 600,
          "Expected response to be a server error (5xx), got " + fmt(resp.status),
          "Expected response not to be a server error (5xx)"
        );
        return toApi;
      },
    });
    Object.defineProperty(toApi, "json", {
      enumerable: true,
      get() {
        let isJson = false;
        try {
          resp.json();
          isJson = true;
        } catch (_) {
          isJson = false;
        }
        check(isJson, "Expected response to be valid JSON", "Expected response not to be valid JSON");
        return toApi;
      },
    });

    return toApi;
  }

  const pm = {
    environment: wrapScope(globalThis.env),
    globals: wrapScope(globalThis.globals),
    collectionVariables: wrapScope(globalThis.folder),
    variables: pmVariables,
    test: globalThis.test,
    expect(actual) {
      return makeChai(actual, false, false);
    },
  };

  if (typeof globalThis.request !== "undefined") {
    const req = globalThis.request;
    const reqHeaders = {
      get(name) {
        return req.getHeader(String(name));
      },
      has(name) {
        const v = req.getHeader(String(name));
        return v !== undefined && v !== null;
      },
      add(header, value) {
        if (header && typeof header === "object") {
          req.setHeader(String(header.key), header.value === undefined ? "" : String(header.value));
        } else {
          req.setHeader(String(header), value === undefined ? "" : String(value));
        }
      },
      upsert(header, value) {
        reqHeaders.add(header, value);
      },
      remove(name) {
        req.removeHeader(String(name));
      },
      all() {
        return req.headers;
      },
      each(fn) {
        const list = req.headers;
        for (let i = 0; i < list.length; i++) {
          fn(list[i]);
        }
      },
      toObject() {
        const out = {};
        const list = req.headers;
        for (let i = 0; i < list.length; i++) {
          out[list[i].key] = list[i].value;
        }
        return out;
      },
      count() {
        return req.headers.length;
      },
      [Symbol.iterator]() {
        const list = req.headers;
        let idx = 0;
        return {
          next() {
            if (idx < list.length) {
              return { value: list[idx++], done: false };
            }
            return { value: undefined, done: true };
          },
        };
      },
    };
    Object.defineProperty(reqHeaders, "length", {
      enumerable: true,
      get() {
        return req.headers.length;
      },
    });

    const pmRequest = {
      headers: reqHeaders,
      addHeader(header, value) {
        reqHeaders.add(header, value);
      },
      removeHeader(name) {
        reqHeaders.remove(name);
      },
    };
    Object.defineProperty(pmRequest, "method", {
      enumerable: true,
      get() {
        return req.method;
      },
    });
    Object.defineProperty(pmRequest, "url", {
      enumerable: true,
      get() {
        return req.url;
      },
    });
    Object.defineProperty(pmRequest, "body", {
      enumerable: true,
      get() {
        return req.body;
      },
    });
    pm.request = pmRequest;
  }

  if (typeof globalThis.response !== "undefined") {
    const resp = globalThis.response;
    const respHeaders = {
      get(name) {
        return resp.header(String(name));
      },
      has(name) {
        const v = resp.header(String(name));
        return v !== undefined && v !== null;
      },
      all() {
        return Object.keys(resp.headers).map((k) => ({ key: k, value: resp.headers[k] }));
      },
      each(fn) {
        const keys = Object.keys(resp.headers);
        for (let i = 0; i < keys.length; i++) {
          fn({ key: keys[i], value: resp.headers[keys[i]] });
        }
      },
      toObject() {
        return Object.assign({}, resp.headers);
      },
      [Symbol.iterator]() {
        const list = respHeaders.all();
        let idx = 0;
        return {
          next() {
            if (idx < list.length) {
              return { value: list[idx++], done: false };
            }
            return { value: undefined, done: true };
          },
        };
      },
    };

    const pmResponse = {
      headers: respHeaders,
      text() {
        return resp.text();
      },
      json() {
        return resp.json();
      },
    };
    Object.defineProperty(pmResponse, "code", {
      enumerable: true,
      get() {
        return resp.status;
      },
    });
    Object.defineProperty(pmResponse, "status", {
      enumerable: true,
      get() {
        return resp.statusText;
      },
    });
    Object.defineProperty(pmResponse, "responseTime", {
      enumerable: true,
      get() {
        return resp.durationMs;
      },
    });
    Object.defineProperty(pmResponse, "responseSize", {
      enumerable: true,
      get() {
        return resp.bodyLen;
      },
    });
    Object.defineProperty(pmResponse, "to", {
      enumerable: true,
      get() {
        return makeResponseTo(resp, false);
      },
    });
    pm.response = pmResponse;
  }

  globalThis.pm = pm;
})

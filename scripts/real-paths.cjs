// Windows does not tell a process without the right to pass through closed
// folders what the full path of a file is, not even of its own. Vite and others
// ask Windows directly. Then Node finds the path out itself, link by link.
"use strict";
const fs = require("fs");
const refused = (e) => e?.syscall === "realpath" && (e.code === "EPERM" || e.code === "EACCES");

const { realpath, realpathSync } = fs;
const nativeSync = realpathSync.native;
realpathSync.native = (path, options) => {
  try {
    return nativeSync(path, options);
  } catch (e) {
    if (refused(e)) return realpathSync(path, options);
    throw e;
  }
};

const native = realpath.native;
realpath.native = (path, options, done) => {
  if (typeof options === "function") [options, done] = [undefined, options];
  native(path, options, (e, found) => (refused(e) ? realpath(path, options, done) : done(e, found)));
};

const later = fs.promises.realpath;
fs.promises.realpath = async (path, options) => {
  try {
    return await later(path, options);
  } catch (e) {
    if (refused(e)) return realpathSync(path, options);
    throw e;
  }
};

// For those that import single functions.
require("module").syncBuiltinESMExports();

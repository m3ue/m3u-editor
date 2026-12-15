<?php

/*
 * Kept only for installs from before the Rust app: their update check fetches this file from
 * GitHub (the branch they were built from) and reads the version key for that branch. The app
 * itself reads app/config/editor.json, and CI fails when these versions don't match its.
 */

return [
    'version' => '1.0.0-alpha.2',
    'dev_version' => '1.0.0-alpha.2-dev',
    'experimental_version' => '1.0.0-alpha.2-exp',
];

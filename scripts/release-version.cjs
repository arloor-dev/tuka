// Only the two supported channels are publishable. Platform metadata belongs to tags, not Cargo.
function parseSemver(version) {
  const match = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-alpha\.([1-9]\d*))?$/.exec(version);
  if (!match) throw new Error(`Expected X.Y.Z or X.Y.Z-alpha.N, got ${version}`);
  const [major, minor, patch, alpha] = match.slice(1).map(n => Number(n ?? 0));
  if (![major, minor, patch, alpha].every(Number.isSafeInteger)) throw new Error(`Version overflow: ${version}`);
  return { major, minor, patch, alpha };
}

function compare(a, b) {
  return a.major - b.major || a.minor - b.minor || a.patch - b.patch ||
    (a.alpha && b.alpha ? a.alpha - b.alpha : b.alpha - a.alpha);
}

function releasePlan(current, args, platform, code) {
  const { alpha, stable, bump, version } = args;
  const before = parseSemver(current);
  if ((version != null && (alpha || stable || bump)) || (stable && (alpha || bump))) {
    throw new Error('Conflicting release options: --version, --stable, --alpha, --bump');
  }
  if (bump && !['major', 'minor', 'patch'].includes(bump)) throw new Error(`Invalid bump: ${bump}`);
  let nextVersion = current;
  if (version != null) {
    nextVersion = version;
  } else if (stable) {
    if (!before.alpha) throw new Error('--stable requires an Alpha version');
    nextVersion = current.split('-')[0];
  } else if (alpha && before.alpha && !bump) {
    nextVersion = `${current.split('-')[0]}-alpha.${before.alpha + 1}`;
  } else if (bump || alpha) {
    if (before.alpha && !alpha) throw new Error('Use --stable to promote Alpha, or --alpha to continue');
    const { major, minor, patch } = before;
    nextVersion = bump === 'major' ? `${major + 1}.0.0`
      : bump === 'minor' ? `${major}.${minor + 1}.0` : `${major}.${minor}.${patch + 1}`;
    if (alpha) nextVersion += '-alpha.1';
  }
  const target = parseSemver(nextVersion);
  if (compare(target, before) < 0) throw new Error(`Refusing downgrade: ${current} -> ${nextVersion}`);
  const android = platform === 'android';
  if (android && (!Number.isSafeInteger(code) || code <= 0 || code > 2100000000)) throw new Error('Invalid Android versionCode');
  const tagName = `v${nextVersion}+${android ? `android.code.${code}` : platform}`;
  const flags = target.alpha ? ['--prerelease', '--latest=false'] : [android ? '--latest' : '--latest=false'];
  return { nextVersion, tagName, flags };
}

// Stable notes span all intermediate Alphas. Android history is ordered by code, not SemVer.
function previousTag(tags, platform, version, code) {
  const target = parseSemver(version);
  let best;
  for (const tag of tags.split(/\r?\n/)) {
    const match = platform === 'android'
      ? /^v([^+]+)\+(?:android\.)?code\.(\d+)$/.exec(tag)
      : new RegExp(`^v([^+]+)\\+${platform}$`, 'i').exec(tag) || new RegExp(`^${platform}-v(.+)$`, 'i').exec(tag);
    if (!match) continue;
    let parsed;
    try { parsed = parseSemver(match[1]); } catch { continue; }
    if (!target.alpha && parsed.alpha) continue;
    const n = Number(match[2]);
    if (platform === 'android' ? n >= code || n <= (best?.n ?? 0)
      : compare(parsed, target) >= 0 || (best && compare(parsed, best.parsed) <= 0)) continue;
    best = { tag, parsed, n };
  }
  return best?.tag ?? '';
}

module.exports = { parseSemver, releasePlan, previousTag };

'use strict';
const assert = require('node:assert/strict');
const { createHash, createPrivateKey, createPublicKey, verify } = require('node:crypto');
const test = require('node:test');
const { utils } = require('ssh2');
const { fixtureKeyPair } = require('./ed25519.cjs');

// Derive reproducible, public test vectors; neither fixture uses these as an identity.
for (const [label, index] of [['public key', 35], ['seed', 65]]) {
  test(`OpenSSH Ed25519 preserves a leading zero in the ${label}`, () => {
    const seed = createHash('sha256').update(`Portico QA public test vector ${index}`).digest();
    const pkcs8 = Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), seed]);
    const key = createPrivateKey({ key: pkcs8, type: 'pkcs8', format: 'der' });
    const expected = createPublicKey(key);
    const x = Buffer.from(expected.export({format: 'jwk'}).x, 'base64url');
    assert.equal((label === 'public key' ? x : seed)[0], 0);

    const pair = fixtureKeyPair(key);
    const priv = utils.parseKey(pair.private);
    const pub = utils.parseKey(pair.public);
    assert.ok(!(priv instanceof Error) && !(pub instanceof Error), 'ssh2 must parse both halves');
    assert.equal(pub.type, 'ssh-ed25519');
    assert.equal(createPublicKey(pub.getPublicPEM()).export({format: 'jwk'}).x, x.toString('base64url'));
    assert.ok(priv.getPublicSSH().equals(pub.getPublicSSH()));
    const message = Buffer.from('Portico QA Ed25519 round trip');
    assert.ok(verify(null, message, expected, priv.sign(message)));
  });
}

test('new peers get different, in-memory identities', () => {
  assert.notEqual(fixtureKeyPair().public, fixtureKeyPair().public);
});

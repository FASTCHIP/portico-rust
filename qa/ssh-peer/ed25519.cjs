'use strict';
const { generateKeyPairSync } = require('node:crypto');
const { parsePrivateKey } = require('sshpk');

// QA only. ssh2 1.17's key generator drops leading zeroes from Ed25519 public
// keys (mscdex/ssh2#1390). Keep ssh2 as the independent protocol peer, but use
// Node for fresh keys and sshpk for OpenSSH serialization. No keys go on disk.
function fixtureKeyPair(privateKey = generateKeyPairSync('ed25519').privateKey) {
  const key = parsePrivateKey(privateKey.export({type: 'pkcs8', format: 'pem'}), 'pkcs8');
  return {private: key.toString('openssh'), public: key.toPublic().toString('ssh')};
}

module.exports = { fixtureKeyPair };

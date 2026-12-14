# Code from others, kept here as files

`jsQR.js` reads a QR code out of a picture: the camera button in Send uses it where the browser has
no reader of its own (Safari on an iPhone). It is the file `dist/jsQR.js` of the package `jsqr`
1.4.0 on npm, unchanged (sha256 `bc40c8a15196236b2314db0856f72ca0b49980cd5413b8c852a7349f5fee0859`),
under the Apache License 2.0 (`jsQR.LICENSE`). It asks the network for nothing and touches nothing
of the page: it is given a picture's points and answers with the text.

It is a file here and not a line in `package.json` so that the screens build as they are in any
folder, with no install.

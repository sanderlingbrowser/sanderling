# Trying the call services

`join.js` opens a call service as a guest with a made-up camera and microphone and writes down what
the page asked for, what failed and whether sound and pictures went both ways. It never signs in and
stops at robot checks. The lines of `start.txt`:

    zoom https://zoom.us/test
    meet <link>
    teams <link>

Pictures are in the log as lines `PICTURE name data` (base64).

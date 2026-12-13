FROM "/home/ubuntu/rootfs/alpine"

ENV DEMO_GREETING=Hello from Crabber

# Package the Alpine release information as a build artifact.
RUN . /etc/os-release && printf 'Built from %s\n' "$PRETTY_NAME" | tee /etc/crabber-demo.txt

CMD ["/bin/sh", "-ec", "echo \"$DEMO_GREETING\"; cat /etc/crabber-demo.txt; echo \"Container PID: $$\""]

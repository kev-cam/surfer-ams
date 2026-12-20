# The spectrum of a time signal (FFT)

The spectrum pane shows the FFT of an analog row: the spectrum of what a
transient run (or any real signal) does over a stretch of time, beside the
spectra and frequency tables the pane already shows.

## Taking an FFT

Show the signal as an analog row (*Analog → Step* or *Interpolated* in its
menu), then either choose *Analog → FFT* in the row's menu, or
*Add… → FFT of a row* in the spectrum pane, or type
`spectrum_fft_add top.out`.  The pane opens with the FFT as a curve, named
after the signal with "(FFT)"; hovering over its name says what it was
taken of.

Above the plot, once an FFT is shown, three settings apply to all FFTs:

- **Window**: *Rectangular* (exact for a signal with a whole number of
  periods in the span, the most leakage otherwise), *Hann* (the default)
  or *Blackman-Harris* (the least leakage, for distortion and spurs 90 dB
  down, with wider lines).
- **Points**: 1024 to 1048576 samples (16384 by default).
- **Span**: *view*, what the waveform view shows of the signal, so that
  zooming and scrolling move the FFT with it; or *markers*, the span
  between the two markers with the lowest numbers.

The FFT is taken again whenever any of these, the span or the signal (a run
being followed) change.

## What it shows

The row is sampled at evenly spaced points over the span, each value as
the row draws it: along the slope of a level + slope event, on the line
between two samples in the *Interpolated* style, the sample in force in
*Step*.  The bins are 1/span apart, from 0 Hz to half the sampling rate.

The values are amplitudes: a sinusoid of amplitude A on a bin reads A
there, whatever the window, and the bin at 0 Hz is the mean.  With the
scale *dB* that is dB of the signal's unit (dBV for a voltage); *|X|* is
the amplitude itself.  The phase (*phase* or *Bode* on the Y axis) is that
of a cosine starting at the start of the span.  The marks A and B read the
curve as they read any other.

A sinusoid with a whole number of periods in the span lands on a bin; one
that does not spreads over its neighbours, which is what the windows trade
off.  For harmonics of a periodic signal, put the markers a whole number of
periods apart and use the rectangular window.

![The FFT of a triangle wave](images/fft-triangle.png)

The triangle wave above (0 to 1 V and back every 2 µs) between markers
4 µs apart: the line at 500 kHz is 8 × 0.5/π² V (−7.8 dBV), its odd
harmonics fall 40 dB a decade (1/k² of it), and the even ones are not
there.

An FFT cannot be taken over a span where the signal has no number
(undefined or not recorded), before its first sample, or of a row that is
not shown or not analog; the pane says which.

## Commands

* `spectrum_fft_add <VARIABLE>`, `spectrum_fft_remove <VARIABLE>`
* `spectrum_fft_window rectangular | hann | blackman-harris`
* `spectrum_fft_points <N>` (1024, 4096, 16384, 65536, 262144 or 1048576)
* `spectrum_fft_span view | markers`

The FFTs and their settings are kept in a saved state.

/* SPDX-License-Identifier: GPL-2.0 */
#ifndef LY2872_LED_FRAME_H
#define LY2872_LED_FRAME_H

#define LY2872_LED_COUNT 5
/* 128 zero bytes hold MOSI low for 327.68 us at 3.125 MHz on each side. */
#define LY2872_LED_RESET_BYTES 128
#define LY2872_LED_DATA_OFFSET LY2872_LED_RESET_BYTES
#define LY2872_LED_FRAME_SIZE (2 * LY2872_LED_RESET_BYTES + 24 * LY2872_LED_COUNT)
#define LY2872_LED_LEVEL 48

/* GRB, MSB first. Each color bit expands to one SPI byte. */
static inline void ly2872_led_encode(unsigned char *frame, unsigned char red,
                                    unsigned char green, unsigned char blue)
{
	unsigned int i, led, channel, bit;
	unsigned char grb[3] = { green, red, blue };

	for (i = 0; i < LY2872_LED_FRAME_SIZE; i++)
		frame[i] = 0;
	i = LY2872_LED_DATA_OFFSET;
	for (led = 0; led < LY2872_LED_COUNT; led++)
		for (channel = 0; channel < 3; channel++)
			for (bit = 0; bit < 8; bit++)
				frame[i++] = grb[channel] & (0x80 >> bit) ? 0xe0 : 0x80;
}

#endif

/* SPDX-License-Identifier: GPL-2.0 */
#ifndef LY2872_LED_FRAME_H
#define LY2872_LED_FRAME_H

#define LY2872_LED_FRAME_SIZE 3072
#define LY2872_LED_DATA_OFFSET 0x5dc
#define LY2872_LED_COUNT 5
#define LY2872_LED_LEVEL 12

/* Stock LY2872 wire format: GRB, MSB first, with the original zero padding. */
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
